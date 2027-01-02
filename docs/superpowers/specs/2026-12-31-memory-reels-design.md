# Daily Memory Reels — Design & Requirements

Date: 2026-12-31
Status: Approved — implemented 2026-12-31 (see the plan's Task 9 report; real-device checks pending)

## 1. Intent

Turn the files already synced onto the computer into **2–3 short daily "memory
reels"** (highlights) that the owner can open from a phone browser URL: a
fullscreen story built from photos/videos grouped around a meaningful context
(a day, a trip, a person, a theme like "beach sunset"), with music. On the phone
the user can **save any photo/video (or the whole reel) to the device** and
**remove items from the reel** so the next reels learn what they care about.

### Why now
- The library already has per-account folders, SHA-256 dedupe, the 30-day bin,
  metadata (category, received, size, mime), and a local AI index (embeddings
  for photos/text, spoken transcripts) that can produce *semantic* context.
- The phone page is a PWA with photo/video viewers, download links and a share
  target — the natural place to watch a reel and save to the camera roll.

### Success looks like
- Every day the computer holds 2–3 new themed reels (one per context/theme of
  the day); opening the reel URL on the phone (same Wi-Fi or installed PWA)
  plays a polished 30–90 s story with music and captions ("Saturday · Beach trip").
- One tap saves a photo to the phone; one tap removes a wrong/awkward item and
  it does not come back in later reels.
- Works fully offline; audio is optional and suggested from a configured
  online catalogue (downloaded server-side) or from uploaded tracks.

## 2. Goals / non-goals / anti-goals

**Goals**
- Deterministic, automatic daily generation (no user action required).
- 2–3 reels/day: the day's media is split into up to 3 themed reels (each
  needs ≥ 3 items); a quiet day gives one reel ("Weekday · N memories").
- Phone-first story player (3–5 s per photo, play videos for ≤ 8 s with sound),
  progress bars, auto-advance, swipe/tap navigation, fullscreen.
- Save to device: per-item download and "Save whole reel" (all items, or the
  rendered MP4 when available).
- Remove item (`Remove from reel`): hides it from this and future reels,
  restorable; never deletes the file.
- Music: pick from (a) uploaded audio in the library, (b) suggested online
  tracks (server downloads once, caches, attributed), (c) none; per-reel mute.
- Optional MP4 export when `ffmpeg` is available on the computer; if missing the
  phone story player is the complete experience (no error).
- All generation server-side; phone only plays JSON + existing media URLs.

**Non-goals (this version)**
- No cloud upload / social publishing; reels stay on this computer and LAN.
- No fully-editable video timeline editor (trim per item ≤ 8 s via existing
  photo-editor/video tools is out of scope; use the video as-is up to the cap).
- No face recognition or named-person clustering (only optional "person" context
  via EXIF/labels if present — see §4).
- No recommendation ML training loop beyond a simple preference memory
  (removed/rejected items, saved items boost).

**Anti-goals (failure even if it runs)**
- Reels that repeat the same media day after day; a reel that includes
  bin-deleted or removed items; a reel that fails to load on iPhone Safari
  (autoplay rules) or Android Chrome; storing copies of photos for reels
  (must reference existing bytes by `<stored_as>+device`); blocking uploads or
  the search worker while generating.

## 3. Constraints

- One binary: `fileserver` (Rust, Salvo) + `deskapp` shell; phone page
  `assets/index.html`; no new heavy dependencies required. Optional `ffmpeg`
  is an external binary detected at runtime (`which ffmpeg`), never bundled in
  the base app (see §9 packaging).
- Existing store layout:
  `<dest>/devices/<slug>/files/<sha12>_<name>`, index in memory (post
  `scale-index`), bin in `.bin/`, search index in `<dest>/search/`.
- Media URLs: `GET /api/download/{stored_as}?device=<slug>&inline=1` supports
  Range/206 (needed for video seek on iOS).
- Phone story playback must obey mobile autoplay: audio starts only after a
  first user tap ("Play with sound"), then persists for the session.
- Permissions: reel routes scoped like Files (`device=<slug>` or `all=1`); admin
  config routes loopback-only.
- Time zone: "day" uses the server's local timezone (`chrono` local date of the
  UTC `received` timestamp), with an optional `config.json` offset override.
- Performance: generation is a background job (like the search worker) with a
  budget (~10 s per reel for 200k media items via the in-memory index); never
  scans file bytes except reading EXIF/embeddings already indexed.
- Offline: reels and their media continue to work on the LAN; online music
  suggestion degrades to "uploaded tracks only".

## 4. What is a "memory" (context) — the selection model

A reel is a **themed context within one calendar day**:

1. **Day bucket** (primary): live, non-bin, non-duplicate media of the account
   pooled into the shared family library (see §4.1) by local date of
   `received` (upload time; EXIF taken-at deferred — see §13).
2. **Split by theme** (the reel unit): within a day, derive up to 3 themes from
   the existing search index where available — top keyword/topic clusters of
   the day's items (e.g. "beach", "food", "birthday", "spoken note").
   - A theme becomes a reel when it has **≥ 3 items**; items without a theme
     or remaining items form a fallback reel ("Weekday · N memories") when
     ≥ 4 items, or merge into the largest theme.
   - A day produces **up to 3 reels** (`per_day` configurable 2–3; default 3).
     If only one theme exists, the day yields 1 reel.
   - Reel ids: `<YYYY-MM-DD>-<theme-slug>` (e.g. `2026-12-31-beach`), fallback
     `<YYYY-MM-DD>-day`.
   - Without the search index (no models): a day has one reel
     (`<YYYY-MM-DD>-day`, title "Weekday · N memories"), selected by
     recency/variety. Themes are computed at generation time and stored as
     `tags` on the reel; the theme slug/title never changes after publish.
3. **People** (implemented): every named person (explicit tags + recognized faces) with ≥ 4 photos gets a rolling reel (`person-<slug>`, title "<Name>'s memories") dated today, refreshed daily; `GET /api/reels?person=<name>` filters to it.
4. **Taken-at** (implemented): daily buckets use EXIF `DateTimeOriginal` when the taken day is inside the 30-day retention window, else the upload day; server-probed video `duration_sec` shortens highlights below the 8 s cap in the phone player and MP4 export.
5. **Places** (implemented): photo/video GPS metadata (EXIF GPS, XMP, and
   QuickTime `©xyz` atoms inside Samsung Motion Photos) is resolved offline to
   a city/country; every place with ≥ 4 media gets a rolling place reel
   (`place-<key>`, e.g. "Georgia memories") independent of upload day. Place
   tokens are excluded from the daily theme splitter.

### 4.1 Whose media — shared family reel

Reels are a **single shared "family" library** over all accounts on the
computer (the user's choice): media from every account is pooled for
generation and viewing, so any logged-in phone sees the same daily family
reels. `device=<slug>` narrows the reel list to one account's items; `all=1`
(the phone's "All users" view) is the default and the normal way to watch
family reels. Admin/config routes remain loopback-only.

### 4.2 Reel scoring / selection

- Per day, candidate themes are ranked by item count × recency × variety
  (mix of photos/videos) × novelty (penalize media used in the last 7 days) ×
  saved-item boost, minus removed items.
- Within a theme select up to `MAX_ITEMS = 12` with photo/video alternation and
  time spread; deterministic seed (reel id) so re-generation is stable.
- Published reels are kept 30 days (items remain in the library); at most
  `per_day` reels per calendar day.

## 5. Data model & storage (`<dest>/reels/`)

```
<dest>/reels/
  index.json              # Reel[] newest-first (metadata only; items reference device+stored_as)
  <reel_id>/cover.jpg     # first photo thumb (or extracted video frame if ffmpeg) — optional
  <reel_id>/reel.mp4      # optional exported video (when ffmpeg available)
  audio/<sha12>_<name>    # cached downloaded music (from online suggestion), SHA-256 named
  audio.json              # {sha, title, artist, source_url, license, downloaded_at}
  memory.json             # learned preferences: removed [{device,stored_as,at}], saved counts by tag
```

```rust
struct Reel {
  id: String,            // e.g. "2026-12-31-beach"
  date: String,          // local day "YYYY-MM-DD"
  title: String,         // "Saturday · Beach trip"
  subtitle: String,      // "14 photos · 1 video"
  tags: Vec<String>,     // ["beach","sunset"], [] if none
  items: Vec<ReelItem>,  // ordered playlist
  audio: Option<ReelAudio>,
  created_at: String,
  status: "ready" | "rendering" | "failed",  // rendering = MP4 export running
  mp4: Option<String>,   // filename under <reel_id>/reel.mp4
}
struct ReelItem {
  device: String, stored_as: String, name: String,
  kind: "photo" | "video", mime: String, size: i64,
  duration_sec: Option<f32>,    // video length (probed client-side? server-side if possible)
  start_sec: Option<f32>,       // optional highlight offset (0 default)
  caption: Option<String>,      // derived tag/snippet (theme, place, transcript)
  added_by: "auto" | "restored"
}
struct ReelAudio {
  source: "library" | "online" | "none",
  sha: String, name: String, title: Option<String>, artist: Option<String>,
  license: Option<String>, url: Option<String>,   // url = original source page
  sha_file: String,                              // file under reels/audio/
}
```

- **Items are references** (`device` + `stored_as`); the reels list filters out
  anything no longer live (deleted/bin) at serve time (defence in depth).
- `memory.json` is the only learning state: removed items & saved counts.

## 6. Generation pipeline (server-side background worker)

A `reels` worker thread (same pattern as the search worker; wake on upload
`notify`, on a 15-min timer, and on demand `POST /api/reels/generate`):

1. **Bucket** all live media across accounts (shared family library, §4.1) by
   local calendar day of `received` (local timezone via `chrono`). Video
   duration is not stored server-side; the phone caps video playback at 8 s.
2. **Filter**: exclude bin-deleted, `memory.removed` (90 days), duplicates
   (first copy only), and items used in the last 7 days unless the day has
   < 4 fresh items.
3. **Theme split (§4)**: use the search index (tags/snippets/embeddings) to
   cluster the day into up to `per_day` themes (≥3 items each); fallback =
   one "day" reel when ≥4 items. Without models, one "day" reel.
4. **Select** up to 12 items per theme: alternate photo/video, unique hashes,
   spread across the day, deterministic seed = reel id.
5. **Context**: title = `Weekday · <Theme>` (or `Weekday · N memories`),
   `subtitle` = "14 photos · 1 video", `tags` = theme words.
6. **Audio**: if uploaded audio exists pick one by duration fit/tag; else if
   the bundled catalogue (§7) has a track, propose one (server downloads and
   caches it on first play/pick); else none.
7. **Publish** `Reel { status: "ready" }` atomically (`tmp` + rename) into
   `reels/index.json`; keep previous reels; prune > 30 days.
8. **Optional MP4 export** (`POST /api/reels/{id}/export`, or auto when ffmpeg
   is installed and `export_mp4_auto` is on): stills `-loop 1 -t 3` with a
   subtle zoompan, videos `-t 8` with sound, audio track mix; output
   `<reel_id>/reel.mp4`; status `rendering` → `ready`; failure leaves the story
   player fully working. Runs in a separate `Command` with timeout, temp files
   in `.tmp/`.

## 7. Music: uploaded tracks + bundled catalogue + online suggestions

The user asked: *"suggest some audio from online which the user can pick and
it can be downloaded at the server side if music is needed and played."*

- **Bundled, editable catalogue**: ship `assets/reels-music.json` (a short list
  of CC0 / public-domain tracks with direct URLs, title, artist, license,
  duration, mood tags). Out of the box the server suggests from this list,
  downloads the chosen track once at the server into `reels/audio/` and plays
  it. The owner can **edit** the list, replace it, or point Settings → Reels &
  music at their own catalogue URL(s) (same JSON shape) + `allow_online_music`
  toggle.
  ```json
  { "tracks": [ {"id":"upbeat-1","title":"Sunny Steps","artist":"…","license":"CC0",
                 "url":"https://…/sunny-steps.mp3","duration":45,"tags":["upbeat"]} ] }
  ```
- **Server download**: fetch the URL (http/https only, ≤ 15 MB, 60 s timeout,
  SHA-256 named file) into `<dest>/reels/audio/`, record `title/artist/license/
  url/downloaded_at` in `audio.json`; re-download only if missing. Catalogue
  cached 24 h (256 KB cap); unreachable → fall back to uploaded audio or none.
- **User picks**: on the reel a **Music** chip lists: current track, uploaded
  library audio (searchable), suggested catalogue tracks for the mood
  (with license + attribution), and "No music". Picking a catalogue track
  triggers the server-side download and switches playback when ready.
- **Security/legal**: only URLs from the configured/bundled catalogue; never
  arbitrary user input per request; license/attribution shown in the reel UI
  ("Music: Sunny Steps · CC0"); deleting the reel/audio removes the cache.
- **Audio playback on phone**: one `<audio>` element per reel (loop), started
  on the user's first tap ("Tap to play with sound"); a video item's own sound
  ducks the music (volume 0.25).

## 8. Server API

All JSON `{ok:true,…}`/`{ok:false,error}` via `json_resp`; reels scoped by
`device=<slug>` or `all=1` exactly like `/api/files`.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/reels?device=&all=1&limit=30` | Today's + recent reels. Default is the **shared family reel** (all accounts); `device=<slug>` narrows to that account's items. Each item includes `url` = `/api/download/<stored_as>?device=<slug>&inline=1` so the phone needs no URL building. |
| `GET` | `/api/reels/{id}?device=&all=1` | One reel with full item list, audio info, `mp4` URL if exported. |
| `POST` | `/api/reels/{id}/save` | Body `{device, hash, stored_as}`: record that the user saved an item to the phone (fire-and-forget) → boosts it in later reels. |
| `POST` | `/api/reels/{id}/remove` | Body `{device, stored_as}` (or `item_index`): remove item from this reel and add to `memory.removed`; returns updated reel. |
| `POST` | `/api/reels/{id}/restore` | Undo a removal (by item key). |
| `POST` | `/api/reels/{id}/reorder` | Optional: `{order:[item keys]}` (drag within reel). |
| `POST` | `/api/reels/{id}/audio` | `{source:"library"|"online"|"none", sha?/track_id?}` — pick music; online triggers server-side download. |
| `POST` | `/api/reels/{id}/export` | Start MP4 export (ffmpeg); returns `{status:"rendering"}` or `{ok:false,error:"ffmpeg not installed"}`. |
| `GET` | `/api/reels/{id}/mp4` | Serve `<reel_id>/reel.mp4` (Range supported) when ready. |
| `POST` | `/api/reels/generate` | Force generation now (loopback or `device` owner). |
| `GET` | `/api/reels/music?mood=&device=` | Uploaded audio + suggested catalogue tracks (bundled + configured URLs) for the picker. |
| `GET/POST` | `/api/admin/reels/config` | loopback: `{enabled, per_day(2..3), music_sources, allow_online_music, export_mp4_auto}`. |
| `GET` | `/api/reels/status` | last generation, count, worker state (`enabled`, `ffmpeg`). |

Notes:
- Removal is **non-destructive** to the library: only `memory.removed` +
  `reel.items` change. The removed media stays in Files/Bin unchanged.
- `GET /api/reels` only returns reels whose date is today or within 30 days;
  always exactly ≤ 3 per day.
- Range/206 for `/api/reels/{id}/mp4` reuses the download handler logic.
- Security: reels are only for the account that owns the media unless `all=1`
  is used by the phone's "all users" view (same rule as Files). Admin config
  and generation forcing are loopback-only.

## 9. Phone UI (browser / PWA)

New bottom tab/chip in the phone page: **Reels** (next to Files / Duplicates /
Bin), plus a "Today's reel" card on top of the library when a reel exists.

```
┌────────────────────────────────────┐
│  Reels           [Today] [Earlier] │
│  ┌──────────────────────────────┐  │
│  │  ▶  Saturday · Beach trip    │  │   ← cover + title + "12 photos · 1 video"
│  │     2 reels today            │  │
│  └──────────────────────────────┘  │
└────────────────────────────────────┘
```

**Story player** (fullscreen overlay, like the viewer):
```
 ──────  ──────  ──────  ──────        ← progress bars (tap side to jump)
 ✕            Saturday · Beach trip    ⋯
 ┌──────────────────────────────────┐
 │           (photo / video)        │  ← object-fit contain, tap to pause
 │                                  │
 └──────────────────────────────────┘
  caption pill:  "beach · sunset · 2 of 12"
  [♫ Music ▾]   [⬇ Save]   [🗑 Remove]  [⛶]
```
- 3.5 s per photo (tap-and-hold pauses, swipe left/right navigates, tap right/left
  edge also navigates), videos play up to 8 s with sound (muted if music on,
  tap unmutes).
- **Save**: `Save` downloads the current item to the phone (anchor
  `download` → `/api/download/...&inline=0`; on iOS this opens the share sheet
  via the File API + `navigator.share` fallback or opens the media so "Save to
  Photos" appears). "Save all" downloads each photo/video in turn (serial, 1 s
  gap) and, when `reel.mp4` is ready, offers "Save reel video".
- **Remove**: asks once ("Remove from this reel? Won't show in future reels" —
  don't ask again in the session), calls `POST /remove`, advances to next
  item; snackbar "Removed · Undo" (8 s) → `POST /restore`.
- **Music picker**: bottom sheet listing current, "Uploaded tracks…", "Suggested
  online" with license line, "No music"; picking online shows download
  progress then plays.
- **Offline / no reels**: "No reel yet today — they appear automatically as you
  upload."; fetch failure shows offline bar (existing).
- Phone story player is the **complete experience** without ffmpeg; the MP4
  export is an extra button ("Save as video") shown only when ready.

**Desktop** (light touch, needed for config + preview):
- Overview: "Today's reels" card list with Open in browser + Export MP4 button.
- Settings → **Reels & music**: enable toggle, reels per day (2–3), music
  catalogue URL(s) + "Allow online music" toggle, auto-export toggle,
  "Generate now" button, status line (last generated, ffmpeg detected or not).

## 10. Selection & learning details (simple, explainable)

- **memory.json**:
  ```json
  { "removed": [{"device":"alex","stored_as":"…","at":"…"}],
    "saved": {"hash": 2},
    "used": {"hash": "2026-12-31"} }
  ```
  Removed items are excluded for 90 days; saved items give +score for 30 days;
  `used` prevents back-to-back reuse (7 days) unless day has < 4 fresh items.
- Reels are **stable for a day** once published; a re-generation same day only
  happens if `POST /generate` is called or new uploads exceed 4 items (then a
  new reel version replaces the old one for that day, preserving manual
  removals/audio picks).
- No AI model is required: tags come from the search index if available;
  without models the title falls back to "Weekday · N memories" and photos are
  picked by recency/variety.

## 11. Code touch points (for the plan)

- `src/store.rs`: exposure of live media per account with category/mime/time
  from the in-memory index (exists: `list_page`, `list`), `media_for_day` helper
  or do bucketing in reels module; `config.json` accessors (exists).
- New `src/reels/mod.rs` (types, storage, generator/worker), `src/reels/music.rs`
  (catalogue + downloader), optional `src/reels/export.rs` (ffmpeg command).
- `src/http_api.rs`: routes §8, reuse `device_from`, `is_loopback`, download
  Range logic; hooks: call `reels::notify_uploaded` on record/restore (like
  `notify_indexed`), and on delete/move-to-bin mark reel items stale (filtered
  at serve time anyway).
- `src/main.rs`: construct `ReelsEngine` (unless `--no-reels`), flags
  `--reels-dir` optional (default `<dest>/reels`), worker start; desktop passes
  config.
- `src/bin/deskapp.rs`: IPC `reels_list`, `reels_config_get/set`, `reels_export`,
  `reels_generate`.
- `assets/index.html`: Reels tab + story player + music sheet + save/remove.
- `desktop/index.html`: Overview reels card, Settings "Reels & music".
- `scripts/build-dmg.sh`: optionally bundle ffmpeg later (opt-in, `BUNDLE_FFMPEG=1`).
- Tests: `tests/reels_api.rs` (generation from temp store, serve, remove/restore,
  music picker offline, export returns error without ffmpeg); unit tests for
  bucketing/scoring/selection determinism.

## 12. Requirement list (numbered, acceptance-oriented)

| # | Requirement | Acceptance |
|---|---|---|
| R1 | Daily automatic reels: a day splits into up to 3 themed reels (each ≥3 items; quiet day → 1 reel), generated server-side with no user action | With themed media on a day, `/api/reels` returns 2–3 reels for that day after the worker runs; `POST /generate` forces; a day with only one theme gives 1 reel |
| R2 | Reel is a context: day + theme title/tags | Reels carry `date`, `title` ("Saturday · Beach trip") and `tags`; without search index one reel "Weekday · N memories" |
| R3 | Selection excludes bin-deleted, duplicates, removed and recently used items | Unit test over fixture index |
| R4 | Stable, deterministic selection for a day | Same day/id/seed yields identical items unless new uploads/removal |
| R5 | Phone story player: fullscreen, progress bars, auto-advance 3.5 s/photo, videos ≤ 8 s with sound, tap/hold/swipe, captions | Manual on Samsung Chrome + iPhone Safari |
| R6 | Save current item to phone; Save all; optional Save reel video when MP4 ready | Works on Android (download) and iOS (share sheet/media save) |
| R7 | Remove item from reel with Undo; never deletes the library file; excluded from 90 days | `POST /remove` → item gone in next `GET`; bin/Files still has it; `/restore` brings back |
| R14 | Saving an item reports back (`POST /save`) and boosts it in later reels | Saving 3× puts that item earlier in the next generated reel |
| R8 | Music: uploaded library audio, suggested tracks from the bundled editable catalogue (assets/reels-music.json) + owner catalogue URLs, server-side download + attribution, or none; per-reel picker; mute | `GET /api/reels/music` lists both out of the box; picking a catalogue track downloads to `reels/audio/`, plays; license shown |
| R9 | Optional MP4 export via ffmpeg, non-blocking, error when ffmpeg missing; story player remains full experience | `POST /export` → 200 rendering or `{ok:false,"ffmpeg not installed"}`; `/mp4` Range works when ready |
| R10 | Reels are a shared family library over all accounts by default (`all=1`); `device=` narrows to one account; admin config loopback-only | Tests; mirror existing Files rules |
| R11 | Reels pruned after 30 days; library untouched | Simulated old dates → gone from list |
| R12 | Desktop Settings "Reels & music" (enable, per-day, catalogue, auto-export, generate now, status) + Overview card | Preview harness + real app |
| R13 | No regressions: uploads, search, bin, dedupe unchanged; generation runs on a worker thread (no blocking) | Existing tests green; `cargo test -- --test-threads=1` |

## 13. Decisions & builder calls

**Decided with the owner**
1. **Reel unit** = themed context within a calendar day: a day splits into up to
   3 reels by theme (≥3 items each); a quiet day gives one "Weekday · N
   memories" reel. Ids `<date>-<theme-slug>` / `<date>-day`.
2. **Music source** = bundled, editable catalogue `assets/reels-music.json`
   (CC0/public-domain tracks) suggested out of the box and downloaded
   server-side on pick; owner can edit it or add catalogue URLs in Settings.
3. **Audience** = shared family reel over all accounts by default; `device=`
   narrows to one account; loopback-only admin config.

**Calls made by the builder** (flag if you disagree)
- EXIF `taken_at` and server-side video duration are **deferred** (v1 buckets
  by upload date `received`; phone caps video playback at 8 s using
  `timeupdate`). No EXIF/ffprobe dependency for v1.
- Save records a server event `POST /api/reels/{id}/save` (fire-and-forget) so
  the saved-items boost has a signal.
- Day boundary = server local timezone via `chrono` (with optional offset in
  `config.json`).
- No third-party music service is hard-coded; the bundled catalogue is a JSON
  asset with explicit license fields.
- Removed items are hidden from reels for 90 days and can be restored; the
  library file is never touched.
- MP4 export is optional via external `ffmpeg` (not bundled by default);
  without it the phone story player is the complete experience.
- Reel retention 30 days; no "favourites forever" in v1.
