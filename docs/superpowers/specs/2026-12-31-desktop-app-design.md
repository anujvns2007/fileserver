# Desktop App + Duplicate Detection — Design

Date: 2026-12-31
Status: Approved (user said "go ahead")

## Intent

Give the server operator a single-click desktop experience: start the file server,
choose where files land, see the sync URL, and browse the received photos/files —
without a terminal. Also detect duplicate content across devices and report it.

## Goals

- Desktop shell (Tauri v2, smallest real webview) for macOS (`.dmg`) and Linux
  (`.AppImage`), with a polished Operate-mode UI ("Photo Sync Desktop").
- In-process server start/stop on port 443 (configurable), storage folder picker
  (default `~/PhotoSync`), LAN URL with copy button, live status.
- Browse received files per account with thumbnails, metadata, download and
  delete; duplicate report grouped by content hash across all accounts/devices.
- Duplicate detection: same SHA-256 uploaded from another device/account, or
  re-sent under a different source/name, is reported. First arrival stores the
  bytes; later arrivals are recorded as duplicate sightings (no extra bytes).
- Server API additions: `GET /api/duplicates`, `DELETE /api/files/{stored}`,
  `GET /api/accounts`, `GET /api/server/info` (localhost-only guard).
- Build scripts: `scripts/build-dmg.sh`, `scripts/build-appimage.sh`.

## Non-goals

- Real authentication, remote administration outside LAN/localhost, cloud sync.
- Code-signing/notarization (local self-use dmg).

## Approaches considered

1. **Tauri 2** (chosen): tiny binary, native webview, Rust backend, easy sidecar
   or in-process server; dmg via `cargo tauri` (or `cargo bundle` fallback) and
   AppImage via Linux build. Trade-off: adds tauri crates + build config.
2. Electron: bigger (~150MB), Node toolchain not installed. Rejected.
3. Plain `.command`/`.desktop` launcher opening the browser: zero code, but no
   native folder picker / browse UI / status. Rejected (user asked for cool UI).

## Design

### Duplicate detection (server)

- Extend the per-device index record with `duplicate_of` (stored_as of the first
  copy, may be in another account). On `record()` when a hash already exists
  anywhere under `dest/devices/*/received.jsonl`:
  - if in the same account: existing behavior (skip, return `duplicate=true`,
    stored_as of existing) — plus append a `sightings` line in the *current*
    account's `received.jsonl` with `duplicate_of`.
  - if in another account: do **not** write a second copy of the bytes; append a
    line `{duplicate_of, hash, name, source, device, size, received}` and return
    `{ok:true, duplicate:true, stored_as:<first>, other_device:<slug>}`.
- `Store::duplicates()` groups by hash: `{hash, size, first: {device,name,stored_as,received},
  copies: [{device,name,source,received}], count}`.
- New endpoints:
  - `GET /api/duplicates` -> `{ok, groups:[...], total_duplicates}`
  - `DELETE /api/files/{stored_as}?device=<username>` -> removes file + index entry
  - `GET /api/accounts` -> `{ok, accounts:[{name,slug,count,bytes}]}`
  - `GET /api/server/info` -> `{ok, dest, url, port, https, running}` (localhost only)
- Localhost guard for admin routes: peer addr must be loopback (Salvo
  `req.remote_addr()`), else 403.

### Desktop app (`src/bin/deskapp.rs` + `src/desktop/`)

- Tauri v2 with a single window loading `desktop/index.html` (inline CSS/JS,
  same design language as the web UI but desktop-width: sidebar nav with
  Overview / Files / Duplicates / Settings).
- Gives the UI a JS bridge (`window.__TAURI__` commands):
  - `get_status()` -> running, url, dest, accounts, file counts
  - `start_server(port, dest)` / `stop_server()`: spawns `fileserver` child
    process (current_exe sibling `fileserver` or `target/release/fileserver`),
    waits for `/api/health`.
  - `pick_folder()` via `rfd` dialog.
  - `open_url(url)` opens the LAN URL in the browser.
- Files/Duplicates views fetch the local server API (`http://127.0.0.1:<port>`).

### Packaging

- `scripts/build-dmg.sh`: `cargo build --release --bin fileserver --bin deskapp`;
  assemble `PhotoSync.app` bundle (Info.plist, MacOS/PhotoSync, Resources/fileserver,
  certs/) with `cargo-bundle` if available else manual + `hdiutil create`.
- `scripts/build-appimage.sh`: Linux target; AppDir + `appimagetool` (documented,
  runs on Linux/CI).
- `tauri.conf.json` minimal config; window 1080x720, min 900x600.

### UI (desktop)

Modern Operate mode: light indigo theme matching the web UI; left sidebar,
top bar with server status pill + Start/Stop; Overview cards (URL + Copy, dest
folder + Change, accounts), Files table with thumbnails + Delete, Duplicates
groups with "same photo" badges, Settings (port, folder, cert dir, autostart
on launch).

## Implementation notes

- Shell built with `wry` + `tao` (no Tauri config/ACL boilerplate): `src/bin/deskapp.rs` spawns the sibling `fileserver` child, IPC commands `status / start_server / stop_server / pick_folder / copy / open_url / delete_file`.
- Duplicate sightings stored as index lines with `duplicate_of` (+ `duplicate_owner` for cross-account) and counted in `duplicates.json`; `Store::duplicates()` returns grouped report; `Store::delete_file()` removes bytes + index.
- macOS `.dmg`: `scripts/build-dmg.sh` (built: `dist/PhotoSync.dmg`). Linux `.AppImage`: `scripts/build-appimage.sh` (needs appimagetool on Linux).
- Known limit: first-launch folder for platform config is `~/PhotoSync`; no code signing on the dmg.

## Verification

- Unit tests for duplicate detection across accounts.
- API tests for localhost guard + duplicates endpoint + delete.
- Build + launch deskapp on this Mac, start server, load UI, verify with curl and
  a headless screenshot.
