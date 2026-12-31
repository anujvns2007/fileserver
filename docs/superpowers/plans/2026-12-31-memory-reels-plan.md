# Daily Memory Reels Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Server-generated daily memory reels (up to 3 themed reels per day over the shared family library) that a phone browser plays as a fullscreen story with music, and where the user can save items to the device or remove items from future reels.

**Architecture:** New `src/reels/` module inside `fileserver`: pure selection/bucketing functions over the in-memory `Store` index, a JSON store under `<dest>/reels/`, a background worker (same pattern as the search worker) woken on upload and a 15-min timer, HTTP routes under `/api/reels`, music catalogue (`assets/reels-music.json` + optional owner URLs) with server-side download cache, optional `ffmpeg` MP4 export. Phone UI gets a Reels tab + story player; desktop gets a reels card and Settings → Reels & music.

**Tech Stack:** Rust 2021, existing deps (`serde_json`, `sha2`, `tokio`, `chrono` added, `reqwest` for catalogue download), Salvo routes, vanilla JS in `assets/index.html` and `desktop/index.html`.

**Spec:** `docs/superpowers/specs/2026-12-31-memory-reels-design.md`

## Global Constraints

- One binary `fileserver`; desktop `deskapp` spawns it (`--port`, `--dest`, `--cert-dir`, `--local-http 44790`); no new heavy bundled deps (ffmpeg external, optional).
- Shared **family** reels: generation pools live media across all accounts (dedupe first copy only, exclude bin-deleted and duplicate sightings). `device=<slug>` on `GET /api/reels` narrows to that account's items; `all=1` (default) = family.
- Day = server local date of `FileEntry.received` via `chrono::Local`; optional `reels_tz_offset_hours` in `config.json`. EXIF taken-at and video duration are NOT extracted in v1; phone caps video playback at 8 s.
- Themes: up to `per_day` (2–3, default 3) reels per day; a theme becomes a reel only with ≥ 3 items; fallback `<date>-day` "Weekday · N memories" when the day has ≥ 4 items or no themes; ids `<YYYY-MM-DD>-<theme-slug>` / `<YYYY-MM-DD>-day`; a day with one theme yields 1 reel.
- Items are **references** (`device` + `stored_as`), never copies; removed items hidden from reels for 90 days, restorable, library file untouched.
- Music: bundled editable catalogue `assets/reels-music.json` (CC0/public-domain tracks: `id,title,artist,license,url,duration,tags`) + owner catalogue URLs from Settings; server downloads chosen track once into `<dest>/reels/audio/` (≤ 15 MB, http/https only, SHA-256 named, 60 s timeout) with attribution in `audio.json`; uploaded library audio also selectable; "No music" allowed.
- All JSON via `json_resp` `{ok:true,…}`/`{ok:false,error:"…"}`; admin routes (`/api/admin/reels/config`) loopback-only via `is_loopback`.
- Reels storage under `<dest>/reels/` (`index.json`, `audio/`, `audio.json`, `memory.json`, `<reel_id>/reel.mp4`), atomic write (tmp + rename).
- Generation runs on a worker thread; never blocks uploads or HTTP handlers. Retention: reels older than 30 days pruned.
- Do not add `Co-Authored-By` trailers; commit with the global gitconfig identity.

## Review Focus

- **Clock/timezone**: an upload at 23:30 local must land on that local day, not UTC tomorrow; `received` strings are UTC ("YYYY-MM-DD HH:MM:SS") — converting must use the local offset (test with a fixed offset config).
- **Stale items**: a file deleted to bin, or a removed item, must never appear in a served reel (filter at serve time, not only generation).
- **Shared library**: dedupe/first copy across accounts — a duplicate sighting from another account must not add a second tile for the same photo in a reel.
- **Unicode/odd names**: theme slug from arbitrary snippet text must be filename/id-safe and non-empty (fallback `day`); unicode names in items are preserved.
- **Offline / unreachable music catalogue**: `GET /api/reels/music` and reel generation must still succeed from bundled/uploaded audio when a configured URL times out or returns HTML.

---

## File Structure

- `Cargo.toml` — add `chrono` (default-features false, features `["clock"]`).
- `src/reels/mod.rs` — `Reel`, `ReelItem`, `ReelAudio`, `Memory`, `ReelsConfig`, `ReelsEngine` (worker, generate, status, config), pure helpers `local_day`, `slugify_tag`, `weekday_name`, `kind_of`.
- `src/reels/select.rs` — `bucket_by_day`, `split_themes`, `select_items`, `title_for`, `subtitle_for`.
- `src/reels/store.rs` — `ReelStore`: load/save `index.json`, `memory.json`, config keys in `<dest>/config.json`; atomic writes; prune.
- `src/reels/music.rs` — catalogue load (bundled asset + config URLs, 24 h cache), `suggest`, `ensure_downloaded`, `available_audio`.
- `src/reels/export.rs` — `ffmpeg_available()`, `export_mp4(...)` renders `<reel_id>/reel.mp4`.
- `src/lib.rs` — `pub mod reels;`.
- `src/http_api.rs` — `AppState.reels: Option<Arc<ReelsEngine>>`; routes + handlers; hooks `notify_reel_uploaded` on record/restore; filter stale items at serve.
- `src/main.rs` — flag `--no-reels`; construct engine; pass into both `AppState`s.
- `src/bin/deskapp.rs` — IPC `reels_list`, `reels_config_get`, `reels_config_set`, `reels_generate`, `reels_export`, `reels_status`.
- `assets/reels-music.json` — bundled catalogue (3–5 placeholder CC0 entries marked for owner completion).
- `assets/index.html` — Reels tab, story player, music sheet, save/remove.
- `desktop/index.html` — Overview "Today's reels" card, Settings → Reels & music.
- `tests/reels_api.rs` — integration tests.

---

### Task 1: `src/reels/` types, time bucketing and slug helpers

**Files:**
- Create: `src/reels/mod.rs`, `src/lib.rs` (add `pub mod reels;`)
- Modify: `Cargo.toml` (add `chrono = { version = "0.4", default-features = false, features = ["clock", "std"] }`)
- Test: in-file `#[cfg(test)]`

**Interfaces:**
- Produces: `pub struct Reel { pub id, pub date, pub title, pub subtitle, pub tags: Vec<String>, pub items: Vec<ReelItem>, pub audio: Option<ReelAudio>, pub created_at: String, pub status: String, pub mp4: Option<String> }` (all `String` where scalar), `ReelItem { device, stored_as, name, kind, mime, size: i64, start_sec: Option<f32>, caption: Option<String>, added_by: String }`, `ReelAudio { source, sha, name, title: Option<String>, artist: Option<String>, license: Option<String>, url: Option<String>, sha_file }`, `Memory { removed: Vec<MemRemoved>, saved: HashMap<String,u32>, used: HashMap<String,String> }`, `ReelsConfig { enabled: bool, per_day: u8, allow_online_music: bool, music_sources: Vec<String>, export_mp4_auto: bool, tz_offset_hours: Option<i32> }` (serde defaults: `enabled: true`, `per_day: 3`, `allow_online_music: true`, `export_mp4_auto: false`, `tz_offset_hours: None`; `per_day` clamped to `2..=3` by `ReelsConfig::normalized`).
- Produces pure helpers: `pub fn local_day(received_utc: &str, offset_hours: Option<i32>) -> String` ("YYYY-MM-DD"; `offset_hours = None` → server local time via `chrono::Local`, `Some(h)` → `FixedOffset` hours east of UTC); `pub fn slugify_tag(s: &str) -> String` (lowercase ascii alnum + `-`, ≤ 24 chars, strip other chars, empty→"day"); `pub fn weekday_name(date: &str) -> String` (e.g. "Saturday"); `pub fn kind_of(name: &str) -> &'static str` ("photo"|"video"|"other").
- Consumes: `FileEntry { hash, name, category, source, size, mime, received, stored_as, duplicate_of, .. }` from `crate::store`.

- [ ] **Step 1: Add `chrono` to `Cargo.toml` and `pub mod reels;` to `src/lib.rs`**
- [ ] **Step 2: Write failing tests** for `local_day("2026-12-31 20:30:00", Some(5)) == "2027-01-01"`, `local_day("2026-12-31 20:30:00", Some(0)) == "2026-12-31"`, `local_day("2026-12-31 20:30:00", None)` equals `Local`-derived day (compare against `chrono::Local`), `slugify_tag("Beach trip!!") == "beach-trip"`, `slugify_tag("") == "day"`, `slugify_tag("海边日落") == "day"` (non-ASCII → fallback, valid id), `slugify_tag("a/b c") == "a-b-c"`, `weekday_name("2026-12-31") == "Thursday"`, `kind_of("a.jpg") == "photo"`, `kind_of("a.mp4") == "video"`, `kind_of("a.pdf") == "other"`; `ReelsConfig::normalized()` clamps `per_day: 9` → `3` and `1` → `2`.
- [ ] **Step 3: Implement** the structs (serde derive, `#[serde(default)]` for optional fields) and the helpers (parse `received` with `chrono::NaiveDateTime::parse_from_str("%Y-%m-%d %H:%M:%S")`, `and_local_timezone(FixedOffset::east_opt(h*3600))` for offsets / `chrono::Local` for `None`).
- [ ] **Step 4: Run** `cargo test --lib reels::` — PASS.
- [ ] **Step 5: Commit** `feat(reels): reel types, local-day bucketing and slug helpers`.

---

### Task 2: Storage, memory and config persistence

**Files:**
- Create: `src/reels/store.rs`; Test in-file.
- Modify: `src/reels/mod.rs` (`pub mod store;`)

**Interfaces:**
- Produces: `pub struct ReelStore { dir: PathBuf, dest: PathBuf, index: Mutex<Vec<Reel>>, memory: Mutex<Memory>, }`; `ReelStore::open(reels_dir: &Path, dest: &Path) -> io::Result<Self>` (creates dir, loads `index.json`, `memory.json`; `dest` is the store root holding `config.json`); `list(&self, device: Option<&str>) -> Vec<Reel>` (newest first; device filter keeps only reels having ≥1 item of that device); `get(&self, id) -> Option<Reel>`; `upsert(&self, reel: Reel)` (replace same id, atomic `index.json` write); `remove_item(&self, id, device, stored_as) -> Option<Reel>` (also push to `memory.removed` with `at`); `restore_item(&self, id, device, stored_as) -> Option<Reel>`; `set_audio(&self, id: &str, audio: Option<ReelAudio>) -> Option<Reel>`; `set_status(&self, id: &str, status: &str, mp4: Option<String>) -> Option<Reel>`; `record_save(&self, hash: &str)`; `is_removed(&self, device, stored_as, now: NaiveDateTime) -> bool` (within 90 days); `mark_used(&self, hashes: &[String], date: &str)`; `used_recently(&self, hash: &str, today: &str) -> bool` (last 7 days); `prune(&self, today: &str)` (drop reels with date < today−30 days); `config(&self) -> ReelsConfig` / `set_config(&self, cfg: ReelsConfig)` persisted in `<dest>/config.json` under key `reels: {…}` (read-modify-write the whole config file, preserving other keys). Each mutation writes the file before returning; lock order: `index` then `memory`, never reverse.
- `Memory` JSON: `{"removed":[{"device","stored_as","at":"YYYY-MM-DD"}],"saved":{"<hash>":n},"used":{"<hash>":"YYYY-MM-DD"}}`.

- [ ] **Step 1: Failing tests**: upsert two reels → `list` newest first; device filter keeps only matching items' reels; `remove_item` drops from reel.items and `is_removed` true; `restore_item` re-adds and `is_removed` false; `prune("2027-02-01")` drops a `2026-12-01` reel but keeps `2027-01-20`; `record_save` increments; config round-trips `per_day: 2` and leaves other keys in `config.json` intact; an item removed from a reel is still gone after reopening the store (`memory.json` persisted); `remove_item` persisted in memory survives a re-`upsert` of the same reel id after reopen; `set_audio(Some)` then `upsert` same id with `audio: None` keeps the picked audio.
- [ ] **Step 2: Implement** atomic save (tmp + rename) like `Store::save_bin_locked`; on open, filter `items` whose `device|stored_as` is in `memory.removed` younger than 90 days; `prune` also drops `memory.used` entries older than 7 days. `upsert` matches the spec's "same-day re-generation preserves manual removals/audio picks": when the incoming reel has the same `id` as an existing one, keep the existing `audio` if the caller left it `None`, and skip items in `memory.removed`.
- [ ] **Step 3: Run** `cargo test --lib reels::store::` — PASS.
- [ ] **Step 4: Commit** `feat(reels): reel index, memory and config persistence`.

---

### Task 3: Theme splitting and deterministic selection

**Files:**
- Create: `src/reels/select.rs`; Modify: `src/reels/mod.rs` (`pub mod select;`)
- Test: in-file.

**Interfaces:**
- Produces: `pub struct DayMedia { pub device: String, pub entry: FileEntry }`; `pub fn bucket_by_day(media: &[DayMedia], offset_hours: Option<i32>) -> BTreeMap<String, Vec<DayMedia>>`; `pub fn split_themes(day: &str, items: &[DayMedia], tags_for: &dyn Fn(&str, &str) -> Vec<String>, per_day: u8, max_items: usize) -> Vec<DraftReel>` where `DraftReel { id: String, date: String, title: String, tags: Vec<String>, items: Vec<DayMedia> }`.
- Rules (from spec §4): tags per item come from `tags_for(hash, name)` (search index snippets/tags, may be empty); a theme = lowercased tag with ≥ 3 items (photo/video); rank themes by item count desc, take ≤ `per_day`; unassigned items join the theme sharing most tags, else form a fallback day reel when ≥ 4 items total in the day; a day with one theme → 1 reel; no tags at all → 1 `<date>-day` reel if ≥ 4 items (≤ `max_items` = 12); `select_items(day_items, seed: &str, max: usize)` alternates photo/video and spreads by received time, deterministic (sort then rotate by hash(seed)).
- `pub fn title_for(date: &str, theme: Option<&str>, n_photos: usize, n_videos: usize) -> String` → `"Saturday · Beach"` when `theme = Some("Beach")` (caller passes the display label; first letter already upper), or `"Saturday · 14 memories"` when `None` (14 = `n_photos + n_videos`); `subtitle_for(n_photos, n_videos) -> String` → `"14 photos · 1 video"` (singular `"1 photo"` / `"1 video"`, zero part omitted: `"14 photos"`).
- `tags_for` source: `SearchEngine::tags_for_hash(&self, hash: &str) -> Vec<String>` — new small method in `src/search/mod.rs` returning the top 3 lowercased title/filename tokens and `"spoken"` if any chunk kind is `"spoken"` (from `index.last_by_hash().get(hash)`); it must not block on models and return `vec![]` when absent. **If the parallel AI agent has already added an equivalent accessor, reuse it instead of adding a duplicate.**

- [ ] **Step 1: Failing tests**: `bucket_by_day` with `offset_hours = Some(5)` puts a `2026-12-31 20:30:00` item in day `2027-01-01` (Review Focus: timezone); two tags ("beach" ×4, "food" ×3) in one day with `per_day=3` → 2 reels `<date>-beach`, `<date>-food`; 10 untagged items day → 1 `<date>-day` reel max 12; 2 items only → no reel; deterministic: calling twice gives identical item order; photo/video alternation when both present; `per_day=1` → largest theme only; 6 items sharing no tags → fallback day reel; a theme whose tag is non-ASCII (e.g. `"海边"`) gets id `<date>-day` (slug fallback) without panic, and a FileEntry named `"海边日落.jpg"` is kept with its name unchanged (Review Focus: unicode).
- [ ] **Step 2: Implement** `bucket_by_day`, `split_themes`, `select_items`, `title_for`, `subtitle_for`.
- [ ] **Step 3: Run** `cargo test --lib reels::select::` — PASS.
- [ ] **Step 4: Commit** `feat(reels): theme split and deterministic item selection`.

---

### Task 4: Music catalogue + server-side download

**Files:**
- Create: `src/reels/music.rs`, `assets/reels-music.json`; Modify: `src/reels/mod.rs` (`pub mod music;`)
- Test: in-file (HTTP mocked via a local `tiny_http`-free approach: use a `std::net::TcpListener` responder thread for the download test).

**Interfaces:**
- Produces: `pub struct Track { pub id: String, pub title: String, pub artist: String, pub license: String, pub url: String, pub duration: Option<f32>, pub tags: Vec<String>, pub source: String }`; `pub fn load_catalogue(assets_dir: &Path, reels_dir: &Path, cfg: &ReelsConfig) -> Vec<Track>` (bundled `assets_dir/reels-music.json` + each configured `music_sources` URL fetched with `reqwest::blocking` 5 s timeout / 256 KB cap, cached 24 h in `<reels_dir>/catalogue-cache.json`, failures logged & skipped; bundled entries with empty `url` skipped); `pub fn suggest(tracks: &[Track], mood: Option<&str>, today: &str) -> Vec<Track>` (filter mood tag if given, deterministic rotate by date hash); `pub struct AudioChoice { pub sha: String, pub name: String, pub stored_as: String, pub device: String }`; `pub fn available_audio(store: &Store) -> Vec<AudioChoice>` (uploads where mime starts `audio/` or name ends `.mp3/.m4a/.wav/.ogg/.flac/.aac`); `pub fn ensure_downloaded(track: &Track, audio_dir: &Path) -> Result<(String, String), String>` returning `(sha, sha_file)` (sha12_name): if `reels/audio/<sha12>_<name>` already exists for a prior `audio.json` entry with the same `url`, return it without HTTP; else validate `http(s)` + ext mp3/m4a/wav/ogg, GET streaming ≤ 15 MB, 60 s timeout, sha256, write tmp+rename, update `audio.json` `{sha: {title, artist, source_url: url, license, sha_file, downloaded_at}}` (keyed by sha; read-modify-write, atomic); reject on failure.
- `assets/reels-music.json`: 3–5 entries `{id,title,artist,license:"CC0",url,duration,tags}` with a `"note": "Replace URLs with verified CC0 tracks; entries with empty url are skipped"`; **entries with empty `url` are skipped** by `load_catalogue` (so the app runs without network and no fake URL is ever downloaded).

- [ ] **Step 1: Failing tests**: `load_catalogue` with a temp dir containing the bundled file reads 3 entries, skips empty-url entries; `suggest` mood filter; `ensure_downloaded` against a local `TcpListener` serving HTTP/1.1 `200 OK` with `Content-Length: 1024` writes `<audio_dir>/<sha12>_x.mp3` and records `audio.json`, second call returns cached path without hitting the listener (listener counts requests); a URL whose body exceeds 15 MB or whose `Content-Length` exceeds 15 MB is rejected with `Err` containing "too large"; `file://` URL rejected; a 500 response rejected; `load_catalogue` with an unreachable `music_sources` URL (`http://127.0.0.1:1/x.json`) still returns the bundled tracks and does not hang beyond the 5 s timeout (Review Focus: offline catalogue).
- Note: `assets/reels-music.json` bundled entries MUST have **empty `url`** until the owner fills them (data's URLs are untrusted and may 404); `load_catalogue` skips empty-url entries, so the downloaded-catalogue path is covered by the test's local listener via a `music_sources` URL, not the bundled data.
- [ ] **Step 2: Implement** `src/reels/music.rs` and the bundled JSON.
- [ ] **Step 3: Run** `cargo test --lib reels::music::` — PASS.
- [ ] **Step 4: Commit** `feat(reels): music catalogue, suggestions and server-side download cache`.

---

### Task 5: Reels engine (worker, generation, status, export helper)

**Files:**
- Create: `src/reels/export.rs`; Modify `src/reels/mod.rs` (engine), `src/lib.rs` unchanged.
- Test: in-file.

**Interfaces:**
- Produces: `pub struct ReelsEngine { rstore: ReelStore, store: Arc<Store>, reels_dir: PathBuf, assets_dir: Option<PathBuf>, search: Option<Arc<SearchEngine>>, notify: (Mutex<bool>, Condvar), last_generated: Mutex<Option<String>>, worker_alive: AtomicBool }`; `ReelsEngine::new(reels_dir: &Path, dest: &Path, store: Arc<Store>, search: Option<Arc<SearchEngine>>, assets_dir: Option<PathBuf>) -> Arc<Self>` (opens `ReelStore::open(reels_dir, dest)`, spawns worker thread: waits on condvar with 15-min timeout or notified flag; when woken and `cfg.enabled` runs `generate_once`; sets `worker_alive` false on exit); `pub fn notify_uploaded(&self)` (sets flag + `notify_all`); `pub fn generate_now(&self, today: &str) -> usize` (synchronous `generate_once`, used by `POST /generate` via `spawn_blocking`); `pub fn status(&self) -> serde_json::Value` (`{ok, enabled, last_generated, reels_today, ffmpeg, worker_alive, per_day}`); `pub fn config(&self) -> ReelsConfig` / `set_config(&self, ReelsConfig)` (via `ReelStore::config_set`, notify); `pub fn reels_dir(&self) -> &Path`; `pub fn reels_store(&self) -> &ReelStore` (handlers need `get`, `set_audio`, `set_status`, `remove_item`, etc.); `pub fn generate_once(&self, today: &str) -> usize`:
  1. Gather media: `store.devices_snapshot()` → for each `DeviceRecord.slug`, `store.list(slug)` → keep `duplicate_of.is_none()` and `kind_of(&entry.name) != "other"`.
  2. Drop `memory.removed` entries younger than 90 days; compute fresh = not in `memory.used` within 7 days; **if a day has < 4 fresh items, use all its items (fresh + used), else use fresh only**.
  3. `bucket_by_day(media, cfg.tz_offset_hours)`.
  4. `tags_for(hash)` = `search.map(|s| s.tags_for_hash(hash)).unwrap_or_default()`; `split_themes(day, items, &tags_for, cfg.per_day, 12)`.
  5. For each `DraftReel`: convert `DayMedia` → `ReelItem { device, stored_as, name, kind, mime, size, start_sec: None, caption: tags_for(hash).first().cloned(), added_by: "auto" }`; title = `title_for(date, theme_display, n_photos, n_videos)` where the theme display label is the theme tag with its first ASCII char uppercased; audio = existing reel's audio if same id exists (preserve manual pick), else `None`; `status = "ready"`, `created_at` = now human UTC, `mp4 = None`; `rstore.upsert(reel)`; `rstore.mark_used(&hashes_of_items, &date)`; `last_generated = now`.
  6. `rstore.prune(today)`.
  Returns the number of reels published.
- **Serving and stale filter live in Task 6** (`http_api`); the engine itself never reads media bytes.
- Note (spec §10): same-day re-generation replaces a day's reel(s) with the freshly computed set; manual removals survive via `memory.removed`, and audio pick survives via `upsert` preserving existing `audio`, provided the incoming reel has the same `id`. The reels route exposes a `POST /api/reels/generate` forcing this.
- `src/reels/export.rs`: `pub fn ffmpeg_available() -> bool` (`Command::new("ffmpeg").arg("-version").output().is_ok()`), `pub fn export_mp4(reel: &Reel, media_paths: &[(PathBuf, &str)], audio: Option<&Path>, out: &Path) -> Result<(), String>` (`media_paths` = `(absolute file path, kind)`): if `!ffmpeg_available()` → `Err("ffmpeg not installed".into())` before touching disk; builds a single `ffmpeg` call: photos as `-loop 1 -t 3 -i <p>` with a subtle `zoompan`, videos as `-t 8 -i <p>`, `-vf scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2:color=#14110f` + `concat` filter, audio `-i <a> -shortest` when `audio.is_some()`, `-c:v libx264 -pix_fmt yuv420p -movflags +faststart`; 300 s timeout (`try_wait` + sleep loop, kill child on timeout); output written to `reel.mp4.tmp` next to `out`, renamed on success, removed on failure. `ffmpeg_available` is checked at call time (not cached) so a later install works.
- Worker calls `export_mp4` automatically after publish only when `cfg.export_mp4_auto && ffmpeg_available()`.
- `pub fn start_export(self: &Arc<Self>, id: &str) -> Result<(), String>` lives in the engine (so the worker thread can call it too and the MP4 path is built by the engine, which knows `store` + `reels_dir`): reads reel, resolves live `(device, stored_as)` → `<dest>/devices/<slug>/files/<stored_as>` and audio file (`reels/audio/<sha_file>` or library audio's `stored_as`), `rstore.set_status(id, "rendering", None)`, spawns a thread: `export_mp4` → `set_status(id, "ready", Some("reel.mp4".into()))` or `set_status(id, "failed", None)`. Returns `Err("ffmpeg not installed")` when `!ffmpeg_available()`, `Err("not found")` for unknown id. The worker calls it automatically after publish only when `cfg.export_mp4_auto && ffmpeg_available()`.
- `POST /api/reels/{id}/export` (Task 6) calls `engine.start_export(id)` and returns `{ok:true,status:"rendering"}` or the error.

- [ ] **Step 1: Failing tests** (no ffmpeg): `ReelsEngine::new` with a temp reels dir + registered account + 5 `record`ed photos on "today" → `generate_once(today)` returns 1 and `rstore.list(None)` has a `ready` reel with 5 items; a removed item is excluded; a duplicate sighting across accounts is not duplicated; `status()` has `ffmpeg: false` and `reels_today: 1`; `export_mp4` returns `Err` containing `"ffmpeg not installed"` when absent; `ffmpeg_available()` is a plain bool check.
- [ ] **Step 2: Implement** engine worker + `generate_once` + `status` + `config` + `export.rs`.
- [ ] **Step 3: Run** `cargo test --lib reels::` — PASS.
- [ ] **Step 4: Commit** `feat(reels): generation engine, worker, status and optional ffmpeg export`.

---

### Task 6: HTTP API + main wiring + upload hook

**Files:**
- Modify: `src/http_api.rs` (AppState `reels: Option<Arc<ReelsEngine>>`, routes, handlers), `src/main.rs` (`--no-reels`, construct, both states), `src/lib.rs` (none).
- Test: `tests/reels_api.rs`.

**Interfaces:**
- `AppState { store, index_path, search, reels: Option<Arc<ReelsEngine>> }`.
- Routes (on the root router next to `api/files`): as spec §8:
  `GET api/reels`, `GET api/reels/{id}`, `POST api/reels/{id}/save`, `POST api/reels/{id}/remove`, `POST api/reels/{id}/restore`, `POST api/reels/{id}/audio`, `POST api/reels/{id}/export`, `GET api/reels/{id}/mp4`, `POST api/reels/generate`, `GET api/reels/music`, `GET api/reels/status`, `GET api/admin/reels/config`, `POST api/admin/reels/config`.
- `GET /api/reels` query: `device=<slug>` (narrow to that device's items), `all=1` default family, `limit` default 30; response `{ok, count, reels:[ReelJson]}` where `ReelJson` = reel fields + `items` each with extra `url: "/api/download/<stored_as>?device=<device>&inline=1"` + `cover: Option<{device, stored_as}>` (first photo item). **Filter stale items at serve**: for each reel, keep only items whose `(device, stored_as)` still exists in `store.list(device)` (build a `HashSet<(String,String)>` once per request from `devices_snapshot` + `list`); drop reels that end up with 0 items; apply the `device=` filter after stale filtering (keep only items of that device; drop empty). `GET /api/reels/{id}` applies the same stale filter and returns `{ok, reel: ReelJson}`; 404 `{ok:false,error:"not found"}` for unknown id.
- `POST remove`/`restore` bodies: `{device, stored_as}`; `save` body: `{device, stored_as, hash}`; `POST audio`: `{source:"library"|"online"|"none", sha?, track_id?}` — for `online` call `music::ensure_downloaded` (blocking via `spawn_blocking`) then set reel.audio to `{source:"online", sha, name, title, artist, license, url, sha_file}`; for `library` resolve the uploaded audio by `sha` across `devices_snapshot` + `list` (match mime starting `audio/` or name ending `.mp3/.m4a/.wav/.ogg/.flac/.aac`), set `audio = {source:"library", sha, name, sha_file: stored_as}`; for `none` set `audio = None`.
- `POST /api/reels/generate` loopback-only (`is_loopback`); runs `spawn_blocking(generate_now(today))`, returns `{ok, generated}`.
- `GET /api/reels/{id}/mp4`: if reel.mp4 set and file exists serve bytes with `Accept-Ranges: bytes`, parse `Range: bytes=a-b` → 206 `Content-Range: bytes a-b/total`, `Content-Type: video/mp4`; else 404 `{ok:false,error:"mp4 not ready"}`.
- `GET /api/reels/music?mood=&device=` → `{ok, uploaded:[{sha,name}], suggested:[{id,title,artist,license,url,duration,tags}]}`; `suggested` empty when `!cfg.allow_online_music` or catalogue unreachable (still 200).
- `GET /api/admin/reels/config` returns `{ok, config}`; `POST` loopback: same fields as `ReelsConfig` (camel/snake: snake_case as struct) → saved + `{ok, config}`.
- `GET /api/reels/status` → engine `status()`.
- Hook: in `notify_indexed` / record / restore paths call `st.reels.notify_uploaded()`.
- `main.rs`: `--no-reels` flag; `assets_dir` = parent of `index_path`; construct engine after store/search (pass `search.clone()`); add `reels: Option<Arc<ReelsEngine>>` to both `AppState` constructions. `serve` static assets must not conflict with `api/reels` routes (register before the static catch-all).
- Auth: same as existing `/api/files` — these routes sit behind the same auth middleware/devices; `device=` from `device_from`; loopback checks for admin/config/generate per spec.

- [ ] **Step 1: `tests/reels_api.rs`** following `tests/search_api.rs` harness (`--http --no-search`, temp dest, built `target/debug/fileserver`): register, upload 4 tiny JPEG files (real byte content, `record` via `/api/upload`) → `POST /api/reels/generate` (loopback) → `GET /api/reels?all=1` returns 1 reel with 4 items; `GET /api/reels/{id}` items have `url`; delete one file to bin → `GET /api/reels/{id}` no longer contains it; `POST /remove` → item gone + `restore` brings it back; `GET /api/reels/music` returns 200 with `uploaded: []` and `suggested` array; `POST /api/reels/{id}/export` returns `ok:false,"ffmpeg not installed"`; `POST /api/admin/reels/config` loopback-only (returns ok from loopback).
- [ ] **Step 2: Run** `cargo test --test reels_api -- --test-threads=1` — should fail (routes missing).
- [ ] **Step 3: Implement** the routes/handlers and main wiring.
- [ ] **Step 4: Run** `cargo test --test reels_api -- --test-threads=1` — PASS; then `cargo test -- --test-threads=1` all green.
- [ ] **Step 5: Commit** `feat(reels): /api/reels endpoints, worker hook and --no-reels flag`.

---

### Task 7: Mobile Reels UI — story player, save, remove, music sheet

**Files:**
- Modify: `assets/index.html`
- Test: manual in headless Chrome against a live temp server with a generated reel; screenshots; plus a JS syntax check.

**Interfaces / behavior (spec §9):**
- New segmented tab `Reels` next to `Files`/`Duplicates`/`Bin` (id `tabReels`, panel content `#reelsList`): cards `{cover image or ▶, title, subtitle, "N items"}` → tap opens the **story player** overlay `#reelOverlay` (fullscreen, z-index above viewer).
- Story player: progress bars per item (top), header `✕` + title + `⋯`; media area `<img>`/`<video>` `object-fit: contain`; photo advance 3.5 s, video plays ≤ 8 s with `timeupdate` cap; tap left/right thirds navigates; press-and-hold pauses; swipe left/right; caption pill `"beach · 2 of 12"`; controls `[♫ Music ▾] [⬇ Save] [🗑 Remove] [⛶]`.
- Save: `<a download>` to `/api/download/{stored_as}?device=<slug>` (no `inline=1`); after click `fetch POST /api/reels/{id}/save {device, stored_as, hash}` fire-and-forget. "Save all" loops items with 1 s delay; if reel `mp4` present offer "Save reel video" linking `/api/reels/{id}/mp4`.
- Remove: confirm once per session (`confirm()` ok here; "Won't show in future reels"), `POST /api/reels/{id}/remove`, advance, snackbar "Removed · Undo" 8 s → `POST /restore`.
- Music sheet (existing `.sheet` component): current, uploaded list (`/api/reels/music`), suggested catalogue tracks with `title · artist · license`, "No music"; pick `POST /api/reels/{id}/audio`; show download spinner; one `<audio>` element, starts on first user gesture ("Tap to play with sound" hint), loop, duck to 0.25 while a video item plays sound.
- Fetch `GET /api/reels?device=<state.device>&limit=30` on entering Reels tab (and refresh button); empty state text.
- Phone for an unauthenticated user: Reels tab only inside the app section (after login).
- Spec §9 also asks for a **"Today's reel" card on top of the library** when a reel exists: compact banner in the Files panel (`#todayReelCard`, shown when the fetched list has a reel dated today, tap → `openReel`).
- Spec §8 `POST /api/reels/{id}/reorder` is marked optional; **skipped in v1** (builder call; not in R1–R14).
- Story player is the complete experience without ffmpeg; "Save reel video" appears only when the reel's `mp4` is ready.

- [ ] **Step 1: Markup + CSS** for the Reels tab, cards, story overlay, music sheet variants; keep warm-paper tokens; run `impeccable detect assets/index.html`.
- [ ] **Step 2: JS**: `loadReels()`, `renderReelsList()`, `openReel(reel, idx)`, `advance`, timer logic, save/remove/restore/music handlers, `closeReel()` (cleanup timers/audio/video).
- [ ] **Step 3: Verify** in headless Chrome against a temp server (4 uploaded JPGs + generate): Reels tab lists 1 reel; story opens fullscreen; advancing moves through 4 items; Remove then Undo restores; `scrollWidth == innerWidth` at 360/390.
- [ ] **Step 4: Commit** `feat(phone): memory reels tab, story player, save/remove/music`.

---

### Task 8: Desktop UI + IPC — reels card and Settings → Reels & music

**Files:**
- Modify: `desktop/index.html`, `src/bin/deskapp.rs` (IPC).
- Test: preview harness (mock IPC) + live app check.

**Interfaces:**
- deskapp IPC: `reels_list` → GET `/api/reels?all=1&limit=30`; `reels_generate` → POST `/api/reels/generate`; `reels_status` → GET `/api/reels/status`; `reels_config_get` → GET `/api/admin/reels/config`; `reels_config_set` `{enabled, per_day, allow_online_music, music_sources, export_mp4_auto}` → POST; `reels_export` `{id}` → POST `/api/reels/{id}/export`.
- Overview: a "Today's reels" panel listing up to 3 cards (title, subtitle, "Open in browser" → `open_url` with `${state.url}/?reel=<id>`, "Export MP4" button only when `status.ffmpeg` true; otherwise meta "MP4 export needs ffmpeg on this computer").
- Settings → **Reels & music** panel (before Search & AI): enable checkbox, reels per day select 2/3, allow online music checkbox, music catalogue URLs textarea (one per line), auto-export checkbox, "Generate now" button, status line (`reels_today`, `last_generated`, `ffmpeg detected/not installed`).
- Phone deep link: if URL has `?reel=<id>` after login, open that reel's story player (small hook in `assets/index.html` `enterApp`).

- [ ] **Step 1: deskapp IPC commands** + compile `cargo build --release --bin deskapp`.
- [ ] **Step 2: Desktop markup/CSS/JS** for the Overview panel and Settings panel; mock IPC entries in `desktop/index.html` preview bridge for `reels_*`.
- [ ] **Step 3: Verify** with preview harness at 1200×800 and live app (`curl http://127.0.0.1:44790/api/reels?all=1`); `impeccable detect desktop/index.html`.
- [ ] **Step 4: Commit** `feat(desktop): today's reels card and Reels & music settings`.

---

### Task 9: Verification on real devices, docs, bundle

**Files:**
- Modify: `README.md` (feature row + API table + flags `--no-reels`), `docs/architecture/http-api.md`, `docs/superpowers/specs/2026-12-31-requirements-progress.md` (new rows R1–R14 mapped), `CHANGELOG.md`.
- Rebuild `scripts/build-dmg.sh` and commit `dist/`.

- [ ] **Step 1: Live run**: relaunch `PhotoSync.app`; upload 5–6 photos from Samsung (real picker) and 1 video; wait for the 15-min timer or `POST /api/reels/generate`; open the phone page → Reels tab → play story on Samsung Chrome and iPhone Safari (WDA); Save one photo (verify file on device via download notification/Photos), Remove one item + Undo; pick an uploaded audio track in Music sheet.
- [ ] **Step 2: ffmpeg export check**: if ffmpeg is absent, confirm the error message; if installed later, run `POST /export` and play `/api/reels/{id}/mp4` (Range).
- [ ] **Step 3: Docs + progress rows**, `cargo fmt`, `cargo clippy`, full `cargo test -- --test-threads=1`.
- [ ] **Step 4: Rebuild DMG + commit + push** `feat(reels): daily memory reels end-to-end verification, docs and bundle`.

---

## Self-review notes

- Spec coverage: R1/R2/R4 → Task 3, 5; R3 → Task 2/5/6 (serve-time filter); R5 → Task 7; R6 → Task 7; R7 → Task 2/6/7; R8 → Task 4/7; R9 → Task 5/6/8; R10 → Task 6; R11 → Task 2; R12 → Task 8; R13 → Task 9 tests; R14 → Task 2/6/7. Music bundled catalogue → Task 4 + `assets/reels-music.json`. Shared family → Task 5/6. Themed split per day → Task 3.
- Decisions: `u8 per_day` (2..=3), `memory.removed` 90 days, `used` 7 days, 30-day prune, `limit` 30 default — all in Tasks 1–2/6 tests.
- Type consistency: `DraftReel` (Task 3) is converted to `Reel` in Task 5; `Track` fields match `reels-music.json` keys; `AudioChoice` from Task 4 reused by Task 6 (`GET /api/reels/music` `uploaded`) and Task 7; `ReelStore` signatures in Task 5's engine match Task 2; `ensure_downloaded(track, audio_dir)` in `spawn_blocking` from Task 6.
- Known deferrals: `POST /reorder` skipped (optional in spec); EXIF taken-at/duration and people/places are explicitly deferred by the spec; `scripts/build-dmg.sh` `BUNDLE_FFMPEG=1` opt-in is out of scope for v1 (ffmpeg detected at runtime only).
