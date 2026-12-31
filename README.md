<p align="center">
  <img src="assets/icon-192.png" alt="Photo Sync logo" width="96" height="96">
</p>

<h1 align="center">Photo Sync</h1>

<p align="center">
  <b>LAN photo &amp; document sync from a phone browser to your computer.</b><br>
  One Rust binary · resumable parallel uploads · QUIC → gRPC → HTTP transport ladder<br>
  desktop app (macOS .dmg / Linux AppImage) · built-in photo/video/document viewers &amp; editor · 30-day bin
</p>

<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-1.80%2B-000?logo=rust&logoColor=white">
  <img alt="Salvo" src="https://img.shields.io/badge/web-Salvo%201.3-b23a0a">
  <img alt="HTTP/3" src="https://img.shields.io/badge/QUIC-HTTP%2F3-EA580C">
  <img alt="gRPC-Web" src="https://img.shields.io/badge/RPC-gRPC--Web-2f7d4f">
  <img alt="License" src="https://img.shields.io/badge/license-MIT-444">
</p>

---

## Table of contents

- [What it does](#what-it-does)
- [Quick start](#quick-start)
- [Architecture](#architecture)
  - [Component map](#component-map)
  - [Request lifecycle](#request-lifecycle)
  - [Transport ladder](#transport-ladder)
  - [Resumable upload state machine](#resumable-upload-state-machine)
  - [Storage layout](#storage-layout)
- [Features](#features)
- [HTTP API](#http-api)
- [Desktop app](#desktop-app)
- [Native CLI](#native-cli)
- [Themes &amp; viewer editor](#themes--viewer-editor)
- [Certificate renewal](#certificate-renewal)
- [Development](#development)
- [Docs](#docs)

---

## What it does

Pick photos, videos, or documents on your phone's browser and they land in a
per-account folder on your computer over the local Wi-Fi — **no app to install
on the phone** and no cloud.

| | |
|---|---|
| **Phone** | Open `https://<ip-dashed>.my.local-ip.co`, register/log in, pick a source (Camera & Photos, Screenshots, Bluetooth, Downloads, Documents, or a folder), choose an optional type filter, press **Start sync**. |
| **Computer** | `fileserver` receives, deduplicates by SHA-256, indexes, and serves a library UI. The desktop app wraps it with a single-click operator shell, QR code, duplicate report, bin, and viewers. |
| **Network** | Same LAN, HTTPS via a publicly-trusted `*.my.local-ip.co` wildcard cert, so Chrome negotiates **HTTP/3 (QUIC)** with zero phone setup. |

---

## Quick start

```bash
# 1. Build
cargo build --release

# 2. Run with HTTPS + HTTP/3 on port 443 (short URL, no :port suffix)
./target/release/fileserver --dest ~/PhotoSync --cert-dir certs

# Other modes
./target/release/fileserver --port 8765 --cert-dir certs   # custom port
./target/release/fileserver --http                          # plain HTTP fallback, port 8765
./target/release/fileserver --no-quic                       # QUIC-only listener (no TCP)
```

Open the printed URL on the phone (e.g. `https://192-168-70-232.my.local-ip.co`),
create an account, pick files, and hit **Start sync**.

**CLI flags**

| Flag | Default | Purpose |
|---|---|---|
| `--port N` | `443` (HTTPS) / `8765` (`--http`) | TCP and UDP listen port |
| `--dest DIR` | `uploads` | Root storage folder (accounts, bin, index) |
| `--cert-dir DIR` | — | Folder with `server.pem` / `server.key` / `chain.pem`; hot-reloaded |
| `--tls-cert`, `--tls-key`, `--tls-chain` | — | Explicit cert files instead of `--cert-dir` |
| `--http` | off | Plain HTTP/1.1 + h2c on TCP (no QUIC listener) |
| `--no-quic` | off | Bind QUIC/UDP only (plain TCP listener off) |
| `--index FILE` | `assets/index.html` | Phone web UI file (falls back to bundled `../Resources/assets/index.html`) |
| `--local-http PORT` | — | Extra plain-HTTP loopback listener (used by the desktop app for media previews) |

---

## Architecture

### Component map

```mermaid
flowchart LR
    subgraph Phone["Phone browser (same Wi-Fi)"]
        UI["assets/index.html<br/>login · upload · library · bin<br/>themes · photo/video/doc viewer"]
    end

    subgraph Desktop["Desktop app — PhotoSync.app"]
        WEB["desktop/index.html<br/>wry + tao webview<br/>(mock IPC in plain Chrome)"]
        DESK["src/bin/deskapp.rs<br/>child process manager<br/>IPC: start/stop, files, bin,<br/>import, cert, QR"]
        WEB <-->|"window.ipc.postMessage<br/>__ipcResult"| DESK
    end

    subgraph Server["fileserver (Rust · Salvo 1.3 · Tokio)"]
        direction TB
        L1["TCP listener :443<br/>HTTP/1.1 + HTTP/2 (TLS)"]
        L2["UDP listener :443<br/>HTTP/3 / QUIC (Quinn)"]
        L3["Loopback HTTP :44790<br/>--local-http (desktop)"]
        R["Router (src/http_api.rs)<br/>REST · gRPC-Web · static · QR"]
        G["gRPC services (src/grpc.rs)<br/>fs.Files: UploadChunk ·<br/>CancelUpload · ListFiles"]
        S["Store (src/store.rs)<br/>accounts · index · sessions<br/>bin · duplicate detection"]
        B["Background tasks<br/>hourly bin purge ·<br/>cert hot-reload (10 s)"]
        L1 --> R
        L2 --> R
        L3 --> R
        R --> G
        R --> S
        G --> S
        S --> B
    end

    subgraph Disk["Disk (dest)/"]
        D1["devices.json"]
        D2["devices/&lt;slug&gt;/files/"]
        D3[".bin/ · .tmp/"]
    end

    UI -->|"HTTPS · gRPC-Web over QUIC<br/>fallback HTTP multipart"| L1
    UI -->|"Alt-Svc: h3"| L2
    DESK -->|"curl / loopback"| L3
    DESK -->|"spawns child process"| Server
    S --> D1
    S --> D2
    S --> D3
```

### Request lifecycle

```mermaid
sequenceDiagram
    autonumber
    participant P as Phone browser
    participant L as Salvo listener (TCP h2 / UDP h3)
    participant R as Router + handlers
    participant G as gRPC / REST
    participant S as Store
    participant F as Disk

    P->>L: GET / (HTTPS)
    L->>R: index_handler
    R-->>P: assets/index.html (no-store)
    P->>R: POST /api/login {username, password}
    R->>S: slug_for_device / password check
    S->>F: read devices.json
    S-->>R: slug + folder
    R-->>P: {ok, slug, folder}
    loop per 2 MB chunk (3 parallel workers)
        P->>G: POST /fs.Files/UploadChunk (gRPC-Web frame)
        G->>S: upload_chunk(device, upload_id, offset, final)
        S->>F: append to .tmp/{upload_id}
        S-->>G: {received, done}
        G-->>P: reply frame + grpc-status trailer
    end
    G->>S: record() — hash, dedupe, move file
    S->>F: devices/{slug}/files/{sha12}_{name}
    S->>F: append received.jsonl
    S-->>G: {stored_as, duplicate}
    G-->>P: 200 OK
    P->>R: GET /api/files?all=1
    R->>S: list() + duplicate sightings
    S-->>R: items
    R-->>P: JSON library
```

### Transport ladder

Every upload tries the best transport the client can use and degrades gracefully:

```mermaid
flowchart TD
    A["Client wants to upload"] --> B{"HTTP/3 (QUIC) available?"}
    B -- "yes (browser via Alt-Svc, native fsclient)" --> Q["gRPC-Web / gRPC over QUIC (UDP 443)"]
    B -- "no" --> C{"HTTP/2 / gRPC-Web endpoint reachable?"}
    C -- "yes" --> H["gRPC-Web over TCP (HTTP/1.1 or h2)"]
    C -- "no" --> M["HTTP multipart POST /api/upload"]
    Q --> Z["Store.upload_chunk (same semantics)"]
    H --> Z
    M --> Z
```

- **QUIC (HTTP/3)** — the server advertises `alt-svc: h3=":443"; ma=2592000`; the
  phone's `x-http-version` header (and the badge) reports `QUIC · gRPC-Web`
  once the browser upgrades.
- **gRPC / gRPC-Web** — hand-rolled protocol on Salvo routes: 5-byte frame header,
  `grpc-status` trailers (native h2c) or a trailer frame (gRPC-Web over HTTP/1.1),
  prost messages generated from `proto/fileserver.proto` via `protox` + `prost-build`.
- **HTTP multipart** — streaming parser (`src/multipart.rs`) writes each file part
  to a temp file while hashing SHA-256; final fallback and used by the mobile
  library "Save edited copy" path.
- **Native client** (`fsclient`) negotiates QUIC → h2c → HTTP.

### Resumable upload state machine

Chunks are idempotent and keyed by `upload_id` + `offset`. After a disconnect the
client asks the server for the acknowledged offset and continues from there —
finished uploads are cached so a resent final chunk returns `Finished` instead of
failing.

```mermaid
stateDiagram-v2
    [*] --> Uploading: POST UploadChunk (upload_id, offset=0)
    Uploading --> Appended: bytes accepted
    Uploading --> AlreadyHas: retry of an acknowledged chunk
    Uploading --> OffsetAhead: client ahead of server
    OffsetAhead --> Uploading: client rewinds to received offset
    Appended --> Uploading: next 2 MB chunk
    Uploading --> Finalizing: final=true
    Finalizing --> Finished: file recorded, hash deduped
    Finished --> Finished: retry returns cached result
    Uploading --> Cancelled: CancelUpload(upload_id)
    Cancelled --> [*]
    Finished --> [*]
```

Three parallel workers stream 2 MB chunks with exponential backoff; a dropped
connection or proxy mid-flight resumes rather than restarting from zero.

### Storage layout

```
<dest>/
├── devices.json                      # accounts: name -> {password (sha256 hex), legacy, slug, first_seen}
├── devices/
│   └── <slug>/
│       ├── files/<sha256[:12]>_<name>
│       └── received.jsonl            # append-only FileEntry index (hash, name, category, source,
│                                     #   size, mime, received, stored_as, duplicate_of, duplicate_owner)
├── duplicates.json                   # cross-account duplicate sightings
├── .bin/
│   ├── index.json                    # BinRecord[] — deleted_at, expires_at (30 days)
│   └── <id>_<stored_as>              # moved bytes, restorable until expiry
└── .tmp/                             # in-flight chunk uploads (swept on start)
```

- **Duplicate detection** — every recorded upload is keyed by SHA-256 across all
  accounts. A repeat upload stores **no extra bytes**; it is recorded as a
  sighting (`duplicate_of`, `duplicate_owner`) and grouped under **Duplicates**.
- **Soft delete / Bin** — `delete_file` moves bytes to `.bin/` and removes the
  index line; items restore for **30 days**, then the hourly task (and startup)
  purges them permanently.

---

## Features

| Area | Capability |
|---|---|
| **Accounts** | Register / login with username + password; one folder per account; legacy device/PIN records migrate to password accounts. |
| **Uploading** | Resumable 2 MB chunks, 3 parallel workers, retry with backoff, idempotent finalization, streaming multipart fallback. |
| **Library** | Files / Duplicates / Bin tabs; kind sections (All, Photos, Videos, Documents) + per-user filter; search, sort, 100-row paging; per-account folders. |
| **Viewers** | Photos: fit-to-screen editor with zoom/pan, fullscreen, rotate, crop (Free/1:1/4:3/16:9/3:4), brightness/contrast/saturation/warmth/hue/sharpen, presets (Vivid, Soft, Dramatic, Cool, Golden, B&amp;W, Sepia, Invert), Auto-enhance, save edited copy. Video: range/206 streaming, play &amp; seek, aspect-preserving, capture frame, trim, mute. Documents: PDF/HTML/text preview + text editing. |
| **Bin** | 30-day retention with restore and permanent delete; previews; expiry purge. |
| **Duplicates** | Cross-account SHA-256 report with thumbnails and Open action. |
| **Themes** | Five switchable themes on phone and desktop: **Paper** (default warm ground), **Midnight** (dark), Ocean, Forest, Sunset — persisted in `localStorage`. |
| **Desktop app** | Single-click `.dmg` / AppImage; start/stop server, folder picker, QR code, drag-drop import, settings (port, certs, autostart) persisted to config, cert expiry + renew, files search/sort/import, bin, duplicates, keyboard shortcuts. |
| **QR code** | Generated server-side as SVG (`/api/qr?data=`), shown in the desktop app to scan with the phone camera and open the page directly. |
| **Transport** | QUIC → gRPC-Web/gRPC → HTTP multipart; `x-http-version` badge on the phone. |

---

## HTTP API

| Method | Path | Notes |
|---|---|---|
| `GET` | `/` | Phone web UI (`assets/index.html`, no-store) |
| `GET` | `/api/health` | `{ok, transports, grpc_web}` + `x-http-version` |
| `POST` | `/api/register` | `{username, password}` → creates account folder |
| `POST` | `/api/login` | `{username, password}` → `{ok, slug, folder}` |
| `GET` | `/api/files` | `?all=1` returns every account's files with `device` |
| `GET` | `/api/download/{stored_as}?device=&inline=1` | Range/206 streaming, correct MIME, inline or attachment |
| `POST` | `/api/upload` | multipart fallback (`X-Device`, fields `category`, `source`, `hash`) |
| `DELETE` | `/api/files/{stored_as}` | loopback-only; soft-delete to Bin |
| `POST` | `/api/bin` | JSON `{names:[stored_as]}` bulk move to Bin |
| `GET` | `/api/bin` | bin list with `days_left` |
| `POST` | `/api/bin/{id}/restore` | restore from Bin |
| `DELETE` | `/api/bin/{id}` | purge permanently |
| `GET` | `/api/bin/{id}/preview` | inline preview bytes |
| `GET` | `/api/duplicates` | grouped duplicate report |
| `GET` | `/api/accounts` | loopback-only account summary |
| `GET` | `/api/server/info` | loopback-only server info + accounts |
| `GET` | `/api/admin/files` | loopback-only all files (desktop) |
| `POST` | `/api/admin/save` | loopback-only base64 save (edited copies) |
| `POST` | `/api/admin/import` | loopback-only streaming import (drag-drop, Add files) |
| `GET` | `/api/qr?data=` | loopback-only QR SVG |
| `POST` | `/fs.Files/UploadChunk` | gRPC / gRPC-Web (`proto/fileserver.proto`) |
| `POST` | `/fs.Files/CancelUpload` | gRPC / gRPC-Web |
| `POST` | `/fs.Files/ListFiles` | gRPC / gRPC-Web |
| `GET` | `/favicon.svg`, `/icon-192.png`, `/icon-512.png`, `/apple-touch-icon.png`, `/photo-editor.js` | static UI assets |

gRPC messages: `UploadChunkRequest {device, upload_id, offset, final, category, source, name, mime, sha256, size, data}`,
`UploadChunkReply {ok, done, duplicate, stored_as, hash, received, error}`; `ListFiles` → files list.

---

## Desktop app

Single-click operator shell (`src/bin/deskapp.rs`, wry + tao, no Electron) with a
dashboard UI (`desktop/index.html`).

```bash
scripts/build-dmg.sh        # macOS -> dist/PhotoSync.dmg  (PhotoSync.app with icon + bundled fileserver/assets/certs)
scripts/build-appimage.sh   # Linux (needs appimagetool) -> dist/PhotoSync-<arch>.AppImage
```

- **Frame**: sidebar nav (Overview, Files, Duplicates, Bin, Settings) + theme select;
  inline SVG icons; warm-paper default theme with Midnight/Ocean/Forest/Sunset.
- **Overview**: Server panel (status pill, Start/Stop, URL, Copy, Open, QR, storage,
  HTTPS warning, error row), stat cards, accounts table.
- **Files**: kind tabs + per-user select + search + sort + import account + Add files;
  drag-drop import; table with thumbnails; open in viewer; delete → Bin.
- **Duplicates / Bin**: thumbnails, Open, Restore, two-step permanent delete, days-left warning.
- **Settings**: storage folder picker, port, certs folder, autostart checkbox,
  dirty hint, Save &amp; restart, certificate status + renew, version, shortcuts.
- **IPC**: `window.ipc.postMessage({id, cmd, ...})` → `deskapp` spawns a thread per
  request (UI never blocks), returns `window.__ipcResult(id, data)`; commands
  `status`, `start_server`, `stop_server`, `pick_folder`, `pick_files`,
  `import_files`, `admin_files`, `duplicates`, `bin_list`, `bin_restore`,
  `bin_purge`, `delete_file`, `save_file`, `qr`, `copy`, `open_url`,
  `cert_info`, `renew_cert`.
- **Config**: `~/Library/Application Support/PhotoSync/config.json` on macOS,
  `~/.config/PhotoSync/config.json` on Linux — `{dest, port, cert_dir, autostart}`.
- **Preview without the app**: open `desktop/index.html` directly in Chrome — a
  built-in mock IPC bridge (only when `window.ipc` is absent) serves fixture data.
- **Loopback HTTP**: the child `fileserver` is started with `--local-http 44790`
  so `<img>`/`<video>` previews on the file:// webview bypass self-signed TLS.

---

## Native CLI

```bash
cargo build --bin fsclient
./target/release/fsclient --host 192.168.70.232 --port 443 \
    --user rahul --password secret upload ./photo.jpg --category camera --source DCIM
./target/release/fsclient --host ... --user rahul --password secret register   # create account
./target/release/fsclient ... --transport auto|quic|grpc|http list
```

`auto` negotiates QUIC (HTTP/3) → gRPC (h2c) → HTTP and prints the chosen transport.

---

## Themes &amp; viewer editor

- **Switch themes** in the phone page (top-right on login/app) or the desktop
  sidebar; stored in `localStorage` as `ps_theme`. Tokens live in `<style>` on both
  pages (same palette per theme). Default **Paper** follows `DESIGN.md`
  (warm ground `#f4f1ea`, orange `#b23a0a` accent, dark warm sidebar).
- **Shared photo editor** `assets/photo-editor.js` is served at `/photo-editor.js`
  and mounted by both viewers: fit-to-stage canvas (whole photo, correct aspect),
  zoom/pan, fullscreen, rotate, crop, adjustments, effects, auto-enhance, and
  "Save edited copy" (phone uploads to `/api/upload`; desktop uses `save_file` IPC).
- Video: HTTP Range (206) streaming for iOS/Android playback and seek, `object-fit:
  contain` preserves aspect; capture frame, trim via MediaRecorder, mute saved copy.

---

## Certificate renewal

The local-ip.co wildcard cert (`*.my.local-ip.co`, GlobalSign-trusted) is valid
~6 months. Rotate it in place:

```bash
./scripts/renew-cert.sh certs        # downloads from local-ip.co, validates, replaces atomically
```

A server started with `--cert-dir` watches the files and hot-reloads TLS within
~10 seconds — no restart. Schedule monthly with cron:

```
0 4 1 * * /path/to/fileserver/scripts/renew-cert.sh /path/to/fileserver/certs >> /tmp/fileserver-cert.log 2>&1
```

---

## Development

```bash
cargo test                              # 12 unit tests: slug/filename, login/migration, dedupe, bin, chunks
cargo build --release                   # fileserver + fsclient + deskapp
cargo build --release --bin fileserver --bin deskapp && scripts/build-dmg.sh
```

- `scripts/cdp.py` — tiny raw-WebSocket Chrome DevTools helper (`list`, `eval`, `screenshot`; `CDP_HOST`/`CDP_PORT`, used with Samsung `adb forward`).
- `scripts/wda.py` — iPhone WebDriverAgent client (`status`, `screenshot`, `tap`, `url`; `WDA_URL`, `WDA_SID`).
- `scripts/renew-cert.sh`, `scripts/build-dmg.sh`, `scripts/build-appimage.sh`.
- Dev-time UI check: `impeccable detect assets/index.html desktop/index.html`
  (project ignores in `.impeccable/config.json`).

### Source map

| Path | Role |
|---|---|
| `src/main.rs` | CLI args, TLS/cert loading + hot-reload wiring, listeners (TCP+QUIC, loopback), hourly bin purge, banner |
| `src/http_api.rs` | All HTTP routes: UI, auth, upload/download (Range), files, bin, duplicates, admin, QR, static assets, gRPC / gRPC-Web handlers |
| `src/grpc.rs` + `proto/fileserver.proto` | prost-generated messages, `UploadChunk` / `CancelUpload` / `ListFiles` |
| `src/store.rs` | `Store`: accounts, upload sessions, chunk semantics, recording + dedupe, bin retention, listing |
| `src/multipart.rs` | Streaming multipart parser → temp file + SHA-256 while reading |
| `src/quic.rs` | Self-signed cert fallback, LAN addresses, cert reload stream, QUIC listener helpers |
| `src/transport.rs` | Native client transport ladder: QUIC, h3, h2c, HTTP, gRPC framing |
| `src/bin/deskapp.rs` | Desktop shell, config persistence, IPC, child process management, drag-drop, cert ops |
| `src/bin/fsclient.rs` | Native CLI client (register/login/list/upload) |
| `assets/index.html` | Phone UI: login, upload card, library, bin, duplicates, themes, viewers |
| `assets/photo-editor.js` | Shared photo viewer/editor |
| `desktop/index.html` | Desktop dashboard UI |
| `icons/`, `assets/icon-*.png`, `assets/favicon.svg` | App logo and platform icons |

---

## Docs

- Design spec: [`docs/superpowers/specs/2026-12-30-rust-fileserver-design.md`](docs/superpowers/specs/2026-12-30-rust-fileserver-design.md)
- Desktop app design: [`docs/superpowers/specs/2026-12-31-desktop-app-design.md`](docs/superpowers/specs/2026-12-31-desktop-app-design.md)
- Viewers &amp; editing design: [`docs/superpowers/specs/2026-12-31-viewers-editing-design.md`](docs/superpowers/specs/2026-12-31-viewers-editing-design.md)
- Requirements progress record: [`docs/superpowers/specs/2026-12-31-requirements-progress.md`](docs/superpowers/specs/2026-12-31-requirements-progress.md)
- Plans: [`docs/superpowers/plans/`](docs/superpowers/plans/)
- Product truth: [`PRODUCT.md`](PRODUCT.md)
- UI direction / design system: [`DESIGN.md`](DESIGN.md)
