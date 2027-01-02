# Changelog

All notable changes to Photo Sync are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed
- `/music` page redesigned to match the YouTube Music app (dark theme, red
  logo top bar, mood chips "All / New releases / Relax / Party / Old hits /
  English / Punjabi / Bhojpuri", "Song mixes" rows, "Quick picks" 2-column
  grid, "New releases" carousel, Arijit Singh / English / Party shelves, white
  circular play button, floating mini-player above a Home / Search / Library /
  Photos bottom bar, full now-playing sheet with action chips, seek, shuffle /
  repeat and Up next).
- Music catalogue extended with 2025-2027 releases (Dhurandhar / Dhurandhar
  The Revenge 2025-26 soundtracks, Saiyaara 2025, Gehra Hua, Pardesiya, Duniya
  Alag, new Hindi/Punjabi singles), tagged `recent` and ranked first in the
  Popular order: 7,961 tracks at >= 256 kbps.
- Previous YouTube Music-style page (light theme, shelves, mini-player): top app bar + search,
  playlist chips, "Quick picks" hero, horizontal shelves (quick picks, Arijit
  Singh, English hits) with large art covers, song rows with hover play, a
  bottom mini-player and a full-screen now-playing sheet (large art, seek,
  shuffle/repeat, add to playlist, add to reel, up-next list). Every song row
  supports play/pause, download and add-to-reel; all existing features (search,
  language and sort chips, curated and user playlists, ZIP download, paging)
  remain.
- Music catalogue quality: added modern 2010s–2020s Hindi/English/Punjabi hits
  from personal archive.org music libraries (Arijit Singh, party, 90s classics,
  English hits, ~370 tracks) and popularity tiers so modern hits rank above
  1920s jazz; YouTube-upload noise (channel names, "Full Video", emoji
  mojibake, web-rip tags) is stripped from titles and artists.

### Added
- Music catalogue keeps itself updated: `updated_at` stamp in
  `assets/reels-music.json` (shown on `/music`), weekly GitHub Action
  (`.github/workflows/music-catalogue.yml`) that re-runs `scripts/scrape-music.py`
  and commits changes, and mtime-cached catalogue parsing on the server so a
  refreshed file is picked up without a restart.
- Popularity: catalogue tracks carry an archive.org `popularity` baseline;
  `POST /api/reels/music/play` counts a play per account when a track starts
  (★ badge in lists); `GET /api/reels/music?sort=popular|title|default`.
- Playlists and player modes on `/music`: six curated playlists (Top Hits —
  cross-language mix — Bollywood Hits, Romantic, Party Mix, Bhojpuri Hits,
  English Classics), user playlists (`GET/POST/DELETE
  /api/reels/music/playlists`, "＋ New", "Save shown as playlist", open/play
  all/shuffle/ZIP/delete), shuffle and repeat-all / repeat-one buttons.
- "← Photos" back link moved to the top header of `/music` (was at the bottom).
- Remote catalogue sources can now be up to 8 MB (the HQ catalogue is ~3.6 MB).

### Added
- High-quality music catalogue: `assets/reels-music.json` now bundles ~7,500
  tracks at >= 256 kbps (mostly 320 kbps) — Hindi film hits from the archive.org
  "Best of ... Bollywood Songs" series, public-domain/CC0 English recordings
  from the Popular Jazz Archive collections, and a CC BY 4.0 Bhojpuri hit
  collection — each with title, artist, film/album, bitrate, language, license
  and source page. Rebuild with `scripts/scrape-music.py` (idempotent).
- `/music` page: search box (title / artist / film), server-side paging with
  "Load more", bitrate badges, and "Download shown as ZIP" for the visible
  tracks (up to 100).
- `GET /api/reels/music` accepts `q`, `offset`, `limit` and returns `total`; the
  `suggested` list is capped at 40 and `all` is a page (default 100, max 500).
  `GET /api/reels/music/all.zip` is bounded (`ids=` or `lang`/`q`/`limit`, max
  100 tracks, cached tracks first).

### Changed
- Music is now a separate page at `/music` (`assets/music.html`, linked from the
  phone page's **Music** tab): generated per-track thumbnail covers, play/pause,
  prev/next, seek bar, background playback (Media Session), language chips,
  per-track download with friendly `Title - Artist` filenames, **Download all as
  ZIP** (`GET /api/reels/music/all.zip?lang=`), and add-to-reel.
- `GET /api/reels/music` now also returns `all` (the full catalogue) alongside
  the mood/language-rotated `suggested` list.

### Fixed
- Music play button appeared dead on slow/dead links: `GET /api/reels/music/{id}`
  now relays the upstream stream as soon as the first bytes arrive (with Range
  forwarding) instead of blocking on a full download first, and the upstream
  read timeout is 30 s so a dead link errors out visibly in the player.
- Stream-through caching no longer records a truncated fragment when the client
  pauses/seeks/closes mid-download: the server keeps pulling upstream to
  completion and only writes `audio.json` when the stream ended cleanly at the
  expected length. Upstream responses that are not audio (e.g. an HTML error
  page) are rejected with 502.

### Security
- Session bearer tokens (`Authorization: Bearer`, `HttpOnly` cookie) replace the
  trusted `X-Device` identity; all account routes are pinned to the token's
  account and loopback-only `?all=1` remains desktop-only. Logout revokes tokens.
- Security headers on every response: CSP on HTML, `X-Content-Type-Options`,
  `X-Frame-Options`, `Referrer-Policy`, `Permissions-Policy`, HSTS over HTTPS.
- Register is rate-limited like login; multipart uploads capped at 2 GB;
  `admin/save` JSON capped at 64 MB; metadata dirs 0700, files 0600; the
  `certs/` private key is no longer tracked or bundled (gitignore + self-signed
  fallback).
- External OpenAI-compatible endpoints accept an optional API key (sent as
  `Authorization: Bearer`, stored in settings, never echoed back).
- `fsclient` takes `--token` / `FILESERVER_TOKEN`; passwords no longer need to be
  passed on every call.

### Fixed
- Delete affordances on phone: each file row has a 🗑 Move-to-Bin button and the
  open viewer has a 🗑 button (advances to the next file, restores from Bin as
  before); desktop viewer footer has Move to Bin. The file shown in the viewer
  is highlighted and scrolled into view in the list behind it.
- Mobile viewer stuck on an old cached `photo-editor.js` (which showed the photo
  off to the bottom-left in a large surface): service worker is now network-first
  for the shell, `VERSION` v4, and the script URL is versioned `?v=3`.
- Photo viewer prev/next navigation: swipe left/right on mobile (at fit), ‹ / ›
  buttons and ←/→ arrow keys on phone and desktop, with a position counter
  ("2/3"); zoomed photos keep touch scrolling instead of switching photos.
- Phone Files tab shows the shared library again: logged-in users list, search,
  view, duplicate-check and Bin across all accounts (`?all=1` is allowed for
  authenticated users, not just loopback); bulk delete groups by the file's owner.
- Photo viewer: zoomed photos scroll (mouse wheel, drag, touch, scrollbars) instead
  of the old pan-only transform that could not reach parts of a large image;
  plain wheel scrolls, Ctrl/⌘+wheel and pinch zoom around the pointer.
- Downloads stream via `NamedFile` (true Range/206, no whole-file RAM buffering).
- Uploads/record metadata and search index/settings are fsynced; graceful
  shutdown on SIGINT/SIGTERM (drains in-flight uploads); desktop log rotates at
  10 MB; desktop config written atomically.
- `cargo fmt --check` and clippy are clean (CI gates pass).

### Added
- Face tags and recognition: buffalo_l (SCRFD detection + ArcFace embedding ONNX,
  opt-in model download) detects faces in photos; a name field per face chip
  (and clickable face boxes) tags a face as a person, and the same face is then
  recognized and labelled in every other photo. Person-name search returns their
  photos; `/api/faces`, `/api/faces/tag`, `/api/faces/crop`, `/api/faces/people`.
- Daily memory reels: each day the shared family library is gathered into up
  to 3 themed reels (`<date>-<theme>`, "Saturday · Beach trip"), played as a
  fullscreen story on the phone with progress bars, swipe/tap navigation,
  captions, a music picker (uploaded audio, suggested catalogue track, or none),
  Save / Save all, and Remove with Undo (hidden from this and future reels for
  90 days; library file untouched). Music catalogue `assets/reels-music.json` is
  editable and downloaded server-side once when picked into `<dest>/reels/audio/`;
  optional MP4 export when `ffmpeg` is installed; desktop Overview "Today's
  reels" card + Settings → Reels & music; flags `--no-reels`, `--reels-dir`.
- Music player (phone **Music** tab): suggested catalogue tracks with an
  All / Hindi / Bhojpuri / English filter plus uploaded audio — play in place,
  download a track, or add it to a reel. The bundled `assets/reels-music.json`
  now ships 10 open-licensed tracks (public domain / CC0 / CC BY-SA) in Hindi,
  Bhojpuri and English; `GET /api/reels/music?lang=` and
  `GET /api/reels/music/{track_id}` stream the server-side downloaded track with
  Range/206 (`?download=1` = attachment).
- AI search model flexibility: per-model **Use existing folder…** (point at
  model files already on disk), per-model **Hugging Face repo URL**, and
  **External inference servers** (OpenAI-compatible endpoints for embedding,
  reranker and speech), plus `--hf-base-url` / `FILESERVER_HF_BASE_URL`.

### Changed
- AI search embedding defaults to llama.cpp GGUF (GPU) when installed, with ONNX
  Runtime as the CPU fallback; Settings shows the active backend.
- Search privacy controls (per-file Forget, indexing toggle), model download
  Cancel / error / resume hints, Download mirror setting; live voice transcript
  no longer flickers the search box.

### Added
- Built-in local AI search: semantic text + photo search (EmbeddingGemma-2),
  MiniLM reranker, speech search (TinyASR), on-demand model downloads, phone and
  desktop search + mic, Settings → Search & AI.
- PWA install and Android share target.
- Send card (3 tiles, preview sheet, types sheet, per-file cancel), pause/resume.
- Desktop bulk select / Move to Bin, Bin bulk restore/purge, Settings discard.
- Photo editor: filters/presets, flip, vignette, collage builder, save at target
  size (20 KB–2 MB), shared by phone and desktop.
- Five themes, logo/icons, architecture docs.

### Security
- Argon2id password hashing with transparent upgrade of legacy SHA-256 hashes.
- Login rate limiting (10 failed attempts per IP → 30 s lockout, HTTP 429).
- Optional storage quotas (total and per-account) via `/api/admin/quota`.

### Operations
- Server log file + Settings → Server logs viewer; SIGTERM graceful stop;
  `/api/health` uptime/free bytes/search flags; disk-space guard (64 MB);
  startup library consistency check; phone wake lock during uploads.
- CI workflow (fmt, clippy, tests) and tag-driven release workflow; optional
  `CODESIGN_IDENTITY`/`NOTARY_PROFILE` signing+notarization in `build-dmg.sh`.

## [0.1.0] - 2026-12-30

### Added
- Initial Rust/Salvo file server with resumable chunked gRPC-Web uploads,
  QUIC/HTTP3, accounts, duplicate detection, 30-day bin, macOS desktop app.
