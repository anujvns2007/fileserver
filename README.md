<p align="center">
  <img src="assets/icon-192.png" alt="Photo Sync logo" width="96" height="96">
</p>

<h1 align="center">Photo Sync</h1>

<p align="center">
  <b>Sync photos, videos and documents from your phone browser to your computer over local Wi-Fi.</b><br>
  One Rust binary · resumable parallel uploads · QUIC → gRPC → HTTP transport ladder<br>
  desktop app (macOS .dmg / Linux AppImage) · built-in viewers &amp; photo editor · 30-day bin
</p>

<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-1.80%2B-000?logo=rust&logoColor=white">
  <img alt="Salvo" src="https://img.shields.io/badge/web-Salvo%201.3-b23a0a">
  <img alt="HTTP/3" src="https://img.shields.io/badge/QUIC-HTTP%2F3-EA580C">
  <img alt="gRPC-Web" src="https://img.shields.io/badge/RPC-gRPC--Web-2f7d4f">
  <img alt="License" src="https://img.shields.io/badge/license-MIT-444">
</p>

---

## What this app does

Open a URL on your phone (same Wi-Fi), log in, pick photos, videos or documents,
and press **Start sync** — they land in your own folder on the computer. No app
to install on the phone, nothing goes through the cloud.

- **Phone page** — choose a source (Camera & Photos, Screenshots, Bluetooth,
  Downloads, Documents, Videos, or any folder) and an optional type filter
  (All / Photos / Videos / Documents / PDFs). Uploads are resumable and parallel.
- **Library** — every file received, grouped by kind (Photos, Videos, Documents)
  and by account; search, sort, open, download.
- **AI search** — local semantic search over photos, videos, audio and documents,
  plus voice search (type or speak "beach at sunset"). Runs in the same binary
  with small on-device models (EmbeddingGemma-2 text+vision, MiniLM reranker,
  TinyASR speech) downloaded on demand into a configurable models folder; with
  no models installed, search falls back to file names. Embedding defaults to the
  GPU-accelerated **llama.cpp GGUF** model; ONNX Runtime (CPU, with an optional
  CoreML vision path) is the fallback. Manage models in **Settings → Search & AI**:
  download, **Cancel** an in-progress download (it resumes from the partial file
  next time), remove a model, or point downloads at a **Download mirror**
  (`sources.json`'s `hf_base_url`) when the model host is unreachable.
- **Search privacy controls** — per-file **Forget** on a search result removes
  that file from the search index without touching the file itself (a rebuild
  re-adds it); the **Index uploaded files automatically** toggle pauses all
  indexing while keeping filename search. Both are in the desktop app.
- **Viewers &amp; editor** — view photos, play videos, preview PDFs/text. The photo
  viewer is a full editor: zoom/pan, fullscreen, rotate, flip, crop, brightness /
  contrast / saturation / warmth / hue / sharpen, filters &amp; presets (Vivid,
  Soft, Dramatic, Cool, Golden, Vintage, Noir, Fade, Polaroid, Cinematic, B&amp;W,
  Sepia, Invert, Vignette), Auto-enhance, **collage builder**, and saving at a
  chosen file size (e.g. shrink a 10 MB photo to 20 KB or 100 KB while keeping
  aspect ratio and the best quality that fits).
- **Duplicates** — the same photo uploaded again from any device or account is
  detected by SHA-256 and reported instead of stored twice.
- **Bin** — deleted files stay restorable for 30 days, then are removed.
- **Daily memory reels** — each day the library is gathered into up to 3 themed
  reels (photos + videos, captioned "Saturday · Beach trip") that play as a
  fullscreen story on the phone: tap/swipe through items, mute or pick music
  (uploaded audio or the suggested catalogue), save an item to the phone, or
  remove it from this and future reels (Undo restores it). Music comes from
  uploaded audio or `assets/reels-music.json` (downloaded once on the computer
  when picked); MP4 export is an extra when `ffmpeg` is installed. Shared family
  library across all accounts.

  > **Music catalogue (high quality only):** `assets/reels-music.json` is scraped
  > with `scripts/scrape-music.py` — about 7,500 tracks at **≥ 256 kbps MP3**
  > (many 320 kbps): Hindi film hits from the archive.org "Best of … Bollywood
  > Songs" collections (Public Domain Mark), English popular/jazz recordings from
  > the public-domain/CC0 Popular Jazz Archive collections, and a CC BY 4.0
  > Bhojpuri hit collection; each entry carries title, artist, film/album,
  > bitrate, language, license and the archive.org source page. Tracks are
  > downloaded once on first play/pick into `<dest>/reels/audio/` (15 MB cap).
  > Re-run the scraper to refresh, or add your own catalogue URLs in desktop
  > Settings → Reels & music.
- **Music player** — a separate page at `/music` (a **← Photos** link at the top
  returns to the phone page): search by song, artist or film, filter by All /
  Hindi / Bhojpuri / English, sort by **Popular** / A–Z / Default, and page
  through the catalogue ("Load more") with a generated thumbnail and bitrate
  badge per track. Play with play/pause, previous/next, **shuffle**, **repeat
  all / repeat one**, seek bar and background playback (Media Session); every
  track started is counted as a play for your account (shown as ★ popularity,
  used by the Popular sort and the Top Hits playlist). **Playlists**: six
  curated, always-playable playlists (Top Hits — a cross-language mix — Bollywood
  Hits, Romantic, Party Mix, Bhojpuri Hits, English Classics) plus your own —
  **＋ New**, "Save shown as playlist" from any search/filter view, open, play all,
  shuffle, ZIP or delete. Download any track to the phone, **⬇ Download shown as
  ZIP** (up to 100 tracks), or tap **＋** to make a track a reel's music.
  Catalogue tracks start playing immediately (the computer relays the upstream
  stream and caches the complete file once in `<dest>/reels/audio/`); a dead link
  shows an error instead of a silent player.
- **Keeping the catalogue updated** — `assets/reels-music.json` carries an
  `updated_at` stamp (shown on the `/music` page). A weekly GitHub Action
  (`.github/workflows/music-catalogue.yml`, Mondays 03:17 UTC) re-runs
  `scripts/scrape-music.py` and commits the refreshed file when it changes; run
  it by hand from the Actions tab or locally with `python3
  scripts/scrape-music.py` (then `sh scripts/build-dmg.sh` to bundle it). The
  server picks up a changed file on its next request (mtime-cached, no restart).
- **Desktop app** — single-click shell for the computer: start/stop the server,
  pick the storage folder, QR code to open the phone page, import files by
  drag-drop, browse/duplicates/bin, certificate status and renewal.
- **Themes** — Paper (default), Midnight (dark), Ocean, Forest, Sunset on both
  the phone page and the desktop app.
- **Transport** — the phone uses HTTP/3 (QUIC) with gRPC-Web when available,
  falling back to gRPC-Web over TCP and then plain HTTP multipart.

---

## Quick start

### On the computer (server)

```bash
cargo build --release
./target/release/fileserver --dest ~/PhotoSync --cert-dir certs
```

With certs present the server listens on HTTPS port **443** and prints a short
URL such as `https://192-168-70-232.my.local-ip.co` (the wildcard certificate
from local-ip.co is trusted by browsers, so no certificate install on the
phone). Open that URL on the phone, create an account, pick files, **Start sync**.

Other ways to run:

```bash
./target/release/fileserver --port 8765 --cert-dir certs   # custom port
./target/release/fileserver --http                          # plain HTTP, port 8765
./target/release/fileserver --no-quic                       # QUIC/UDP only
```

| Flag | Default | Purpose |
|---|---|---|
| `--port N` | `443` (HTTPS) / `8765` (`--http`) | TCP and UDP listen port |
| `--dest DIR` | `uploads` | Root storage folder (accounts, bin, index) |
| `--cert-dir DIR` | — | Folder with `server.pem` / `server.key` / `chain.pem`; hot-reloaded |
| `--tls-cert`, `--tls-key`, `--tls-chain` | — | Explicit cert files instead of `--cert-dir` |
| `--http` | off | Plain HTTP/1.1 + h2c on TCP (no QUIC listener) |
| `--no-quic` | off | Bind QUIC/UDP only (plain TCP listener off) |
| `--index FILE` | `assets/index.html` | Phone web UI file |
| `--local-http PORT` | — | Extra loopback HTTP listener (used by the desktop app) |
| `--models-dir DIR` | app data `PhotoSync/models` | AI search models folder (can point at an external folder) |
| `--hf-base-url URL` | `https://huggingface.co` | Model download host/mirror (overrides `sources.json`; env `FILESERVER_HF_BASE_URL`) |
| `--no-search` | off | Disable the AI search engine (filename-only search) |
| `--no-reels` | off | Disable daily memory reels (`/api/reels*` answers `reels disabled`) |
| `--reels-dir DIR` | `<dest>/reels` | Reels storage folder (index, memory, cached music) |

AI search environment variables: `FILESERVER_EMBED_BACKEND=gguf|onnx` forces the
embedding backend (default: llama.cpp GGUF when installed, else ONNX),
`FILESERVER_HF_BASE_URL` sets the model download host (same as `--hf-base-url`),
`FILESERVER_LLAMA_CPU=1` keeps llama.cpp on CPU, `FILESERVER_VISION_GPU=1` uses
CoreML for the ONNX vision encoder, and `FILESERVER_GGUF_IMAGE_TOKENS` caps the
GGUF image token budget. Indexing settings (toggle, per-model folder/repo
overrides, external endpoints) live in `<dest>/search/settings.json`; the model
mirror is `hf_base_url` in `<models-dir>/sources.json` (also editable from
Settings).

**Face tags & recognition** — download the face model in Settings → Search &
AI (buffalo_l: SCRFD detection + ArcFace embeddings, ~190 MB, InsightFace
non-commercial research license). Open a photo in the viewer: detected faces get
boxes and a row of face chips with a name field; type a name (e.g. `Anuj`) to
tag that face. The same face in other photos is then recognized and labelled
automatically (`face match`), and typing the person's name in search lists their
photos. Tags/people live in `<dest>/search/faces.jsonl` and
`<dest>/search/people.json`; existing photos are scanned in the background once
the model is installed.

**Models from outside:**

- **Existing folder on disk** — each model row in Settings → Search & AI has
  **Use existing folder…**: pick the folder where that model's files already
  live (for example an `embeddinggemma-2-gguf` folder copied from another
  machine), or switch back to the models folder. Download/Remove are only
  offered for folders the app owns.
- **Hugging Face repo URL** — each model row has a **Hugging Face repo** field
  (`https://huggingface.co/<org>/<repo>`, also accepts `/tree/<rev>` or
  `/resolve/<rev>/…`). Download fetches the manifest's files from that repo
  using the repo's host as the base URL; leave it empty to use the default
  repo. Downloads still verify the pinned sha256, so a different revision with
  different weights is rejected with a clear error.
- **External inference servers** — Settings → Search & AI → *External inference
  servers* accepts an OpenAI-compatible base URL (llama.cpp server, Ollama,
  vLLM, LM Studio, …) per role: Embedding (`/embeddings`), Reranker (`/rerank`,
  then `/score`, then embedding similarity), Speech (`/audio/transcriptions`).
  When set, the running server is used instead of the local model and the
  model row shows **External**; clear the URL to go back to local. The **Test**
  button probes reachability and a 1-item embeddings call.

### On the phone

1. Open the printed URL (or scan the QR code shown in the desktop app).
2. **Create account** (username + password) or log in. Every account has its own
   folder on the computer. Login returns a session token (sent as
   `Authorization: Bearer <token>`; the browser also gets an `HttpOnly` session
   cookie). Requests without a session are rejected with 401 (unless they come
   from loopback, which the desktop shell uses) — the old `X-Device` header alone
   no longer grants access. Log out (`POST /api/logout`) revokes the token.
   The library is **shared across accounts**: any logged-in user can browse,
   search, view/download, duplicate-check and use the Bin for every account's
   files (the phone Files tab shows "All users" by default); new uploads land in
   the uploader's own folder. Use separate server instances if accounts must be
   isolated.
3. Pick a tile: **Photos & videos** (system photo picker on Android/iOS),
   **Files** (documents and any file), or **Folder** (whole folder, where the
   browser supports folder picking).
4. Optionally narrow with **Types** (All files / Photos / Videos / Documents /
   PDFs — remembered on that device), then press **Send N files**. Progress,
   speed and per-file rows appear live with a **Cancel** button on active files.
   Pause stops after the current chunk and **Resume** continues without
   re-sending anything already uploaded; a dropped connection resumes the same way.
5. Switch to **Files**, **Duplicates**, **Bin** or **Reels** below to browse
   what is on the computer. Tap a file to open the viewer/editor; in **Reels**
   tap a reel to play it as a story, **♫ Music** to pick a track, **Save** to
   keep an item, **Remove** to hide it from this and future reels.

**Install and Share**: the page is a PWA — on Android Chrome use *Add to Home
screen / Install app*; on Android you can also share photos from the Gallery to
**Photo Sync** (Share sheet) and they arrive pre-picked in the Send card. On
iPhone, save to Files and pick with the Files tile.

The **Theme** selector at the top-right switches Paper / Midnight / Ocean /
Forest / Sunset; the choice is remembered on that device.

### Saving an edited photo at a smaller size

In the photo viewer press **✎ Edit** → adjust, crop, apply a filter or build a
collage → pick a target under the **Original size** dropdown (20 KB, 50 KB,
100 KB, 250 KB, 500 KB, 1 MB, 2 MB, or **Custom…** KB) → **Save edited copy**.
The editor downscales while keeping the aspect ratio and searches quality so the
saved file is the best quality that fits under the chosen size.

### Desktop app

```bash
scripts/build-dmg.sh        # macOS -> dist/PhotoSync.dmg
scripts/build-appimage.sh   # Linux (needs appimagetool) -> dist/PhotoSync-<arch>.AppImage
```

Open **PhotoSync.app**: the server starts automatically. From the window you can
start/stop it, change the storage folder and port, copy or open the link, show
the QR code, drag files onto the Files view to import them, browse files,
duplicates and the bin, view/edit photos and videos, search by meaning or voice
(model download and models folder live in Settings → Search & AI), and check or
renew the certificate. Settings (folder, port, certs, autostart) are remembered in
`config.json`. Shortcuts: `⌘1`–`⌘5` switch views, `⌘F` searches files, `Esc`
closes the viewer.

### Native CLI

```bash
cargo build --bin fsclient
./target/release/fsclient --host 192.168.70.232 --port 443 \
    --user rahul --password secret upload ./photo.jpg --category camera --source DCIM
./target/release/fsclient --host ... --user rahul --password secret register
./target/release/fsclient ... --transport auto|quic|grpc|http list
```

### Certificate renewal

The local-ip.co wildcard certificate is valid about six months. Rotate it in
place (the server hot-reloads within ~10 seconds, no restart):

```bash
./scripts/renew-cert.sh certs
```

Example monthly cron:

```
0 4 1 * * /path/to/fileserver/scripts/renew-cert.sh /path/to/fileserver/certs >> /tmp/fileserver-cert.log 2>&1
```

---

## Known limits

- **Search**: videos get visual search from one representative frame (extracted
  with macOS AVFoundation, or `ffmpeg` when installed on other platforms; vision
  embedding + `in video` badge + frame thumbnail + faces on that frame) alongside
  spoken words and file name; only the one frame is indexed, not every scene.
  HEIC/HEIF photos are decoded (thumbnails, vision embedding, faces, geo, taken_at) via macOS ImageIO on macOS only — on other platforms they are filename-only; the first backfill after
  installing models runs sequentially and can take minutes on a large library.
  Without models, search matches file names only. Models are never bundled —
  download them in Settings → Search & AI, or copy a models folder and point
  `--models-dir` at it.
- **Location**: photo/video geo metadata (EXIF GPS, XMP, QuickTime `©xyz` / ISO 6709 atoms — including Samsung Motion Photos) is reverse-geocoded offline to a city/country from a bundled gazetteer (GeoNames CC BY 4.0 + Natural Earth). Place names join semantic search, reels ("Georgia memories") and a Places filter; HEIC geo and videos without location atoms are not scanned.
- **Media metadata**: EXIF `DateTimeOriginal` and video duration (MP4/MOV `mvhd`, WebM/MKV EBML) are probed at upload (and backfilled in the background for existing files) into `<dest>/media.jsonl`; daily reels bucket by the EXIF taken day when it falls inside the 30-day window, else by upload day. Named people with ≥ 4 photos get a rolling "<Name>'s memories" reel (`person-<slug>`), next to the place reels.
- **Faces**: the buffalo_l face model (~190 MB) carries the InsightFace
  non-commercial research license and is optional; without it photos show no
  face boxes. Face backfill scans photos and the representative frame of videos
  in the background after startup; other video frames are not scanned.
- **Voice search**: English only (TinyASR English pack). Desktop microphone
  capture inside the macOS webview should be checked by hand after a launch; the
  phone browser is the primary voice surface.
- **Model downloads**: cancelled or interrupted downloads keep a `.part` file and
  resume with HTTP Range on the next attempt. If huggingface.co is unreachable,
  set a mirror in Settings → Search & AI, `--hf-base-url`/`FILESERVER_HF_BASE_URL`,
  or `hf_base_url` in `<models-dir>/sources.json`.
- **External servers**: only the OpenAI-compatible API shape is supported
  (embeddings, `/rerank` or `/score`, audio transcriptions). External embedding
  vectors are truncated to 256-d and re-normalized like the local backends;
  switching embedder or endpoint re-embeds the index. Live word-by-word voice partials are
  local-TinyASR only — external speech servers return the final transcript.
  Endpoint URLs are used as given (`http://` or `https://`), including local
  ones.
- **Auth**: login issues per-session bearer tokens (stored hashed in
  `devices.json`, up to 16 per account) and an `HttpOnly` cookie. The library is
  shared: logged-in users see and can modify every account's files (bin
  restore/purge, delete); uploads go to the uploader's account. There is no
  admin/user role split, and `--http` sends the password in clear text; use
  HTTPS on untrusted Wi-Fi.

---

## Documentation

- [Architecture](docs/architecture/architecture.md) — component map, request
  lifecycle, transport ladder, upload state machine, storage layout
- [HTTP API](docs/architecture/http-api.md) — every route and gRPC service
- [Development](docs/architecture/development.md) — build/test, scripts, source map
- [Design spec](docs/superpowers/specs/2026-12-30-rust-fileserver-design.md)
- [Desktop app design](docs/superpowers/specs/2026-12-31-desktop-app-design.md)
- [Photo editor &amp; viewer guide](docs/photo-editor.md) — filters, presets, collage, save-at-size
- [Viewers &amp; editing design](docs/superpowers/specs/2026-12-31-viewers-editing-design.md)
- [Face tagging &amp; recognition design](docs/superpowers/specs/2026-12-31-face-tagging-design.md)
- [AI search design](docs/superpowers/specs/2026-12-31-ai-search-design.md)
- [Requirements progress record](docs/superpowers/specs/2026-12-31-requirements-progress.md)
- [Plans](docs/superpowers/plans/)
- [Product truth](PRODUCT.md) · [UI design system](DESIGN.md) · [Project rules](CLAUDE.md)
