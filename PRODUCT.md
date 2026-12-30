# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Stack

Rust server (Salvo) + static HTML/CSS/JS frontend, no build step (`assets/index.html`), plus a small desktop shell (`src/bin/deskapp.rs`, wry + tao, no Electron) serving `desktop/index.html`. Native Rust CLI client (`fsclient`) for QUIC/gRPC/HTTP negotiation tests.

## Users

Family members on personal phones syncing photos and documents over home Wi-Fi to one computer, plus the owner (server operator) running the server on that computer. The phone user is non-technical, one-handed, and wants the task to just work. The operator wants to start the server, choose where files land, see the sync URL, and browse what arrived without using a terminal.

## Product Purpose

Copy photos, screenshots, downloads, and documents from a phone to a computer on the same Wi-Fi network, with each account landing in its own folder on the computer. Success: a family member opens a LAN URL, signs in with a username and password, picks what to sync (photos, PDFs, documents, etc.), and the files arrive in that account's folder without setup or app installs.

## Positioning

Zero-install browser sync over the local network with per-account folders, content-addressed dedupe, and a transport ladder (QUIC/HTTP3 for the native client, gRPC streaming and gRPC-Web for native and browser, plain HTTP as final fallback) all served from one small Rust binary — plus a single-click desktop shell for the operator.

## Operating Context

Home Wi-Fi, modern mobile browsers (Android Chrome/Samsung Internet, iOS Safari), phones with camera roll, screenshots, Bluetooth/downloads, documents. The operator runs the server (single binary or the desktop shell) and prints/shows the LAN URL. Files are stored under `<dest>/devices/<slug>/files/`. HTTPS uses a trusted `*.my.local-ip.co` wildcard cert so the phone needs no cert install and Chrome can negotiate HTTP/3; a plain `--http` mode remains as fallback.

## Capabilities and Constraints

- Sign-in is a username + password account (password at least 4 characters, stored as SHA-256 hex in `devices.json`). Legacy device-name/PIN records migrate automatically (the PIN becomes the password). This is not real authentication — it names and separates folders and does not protect access.
- Per-account folders: each account name maps to one folder `<dest>/devices/<slug>/files/` and its own transfer index, kept across devices and sessions.
- File picker supports source categories (Camera & Photos, Bluetooth, Screenshots, Downloads, Documents, Videos, Everything) with extension filters, plus direct type filters (all, photos, videos, documents, PDFs). Android Chrome can pick a folder and walk subfolders; other browsers use the system file picker.
- Content-addressed storage (SHA-256) with dedupe per device/source; resending is skipped.
- Streaming uploads/downloads; large files must not be buffered fully in memory. Uploads send 2 MB chunks, 3 parallel workers, retry with backoff, and resume from the server's acknowledged offset after a dropped connection.
- Transport ladder: QUIC/HTTP3 (native client, via `alt-svc: h3`), gRPC/gRPC-Web streaming (`UploadChunk`, `CancelUpload`, `ListFiles`), HTTP multipart `/api/upload` fallback.
- Desktop operator shell: in-process server start/stop, storage folder picker (default `~/PhotoSync`), LAN URL with copy button, live status, per-account file browsing with thumbnails/metadata, download and delete, and a cross-account duplicate report (first arrival stores bytes, later arrivals are recorded as duplicate sightings). Planned API additions: `GET /api/duplicates`, `DELETE /api/files/{stored}`, `GET /api/accounts`, `GET /api/server/info` (localhost-only guard).
- Undecided: retention/cleanup policy on the computer; real multi-user authentication.

## Brand Commitments

None established. Voice: plain, friendly, family-readable. The current visual theme is an indigo gradient look recorded in DESIGN.md; no additional brand constraints.

## Evidence on Hand

Real device available for verification: Samsung SM-S921B (Android 17) on the same Wi-Fi, with photos in `/sdcard/DCIM/Camera`. `assets/index.html` is the shipping phone UI (login + sync screens); `desktop/index.html` is the desktop shell UI; `.impeccable/sketches/` and `.impeccable/review/` hold earlier iteration evidence.

## Product Principles

- One screen, one obvious action: sign in, pick, start.
- Every device is a first-class citizen with its own folder.
- Plain language over protocol names; show the transport only as status.
- Never lose or duplicate a file; resync is safe.
- Works on a phone before it works on a desktop.
- The operator's job belongs in one window: start, see where files land, browse what arrived.

## Accessibility & Inclusion

Large tap targets (≥44px), readable contrast on phone outdoors, no reliance on hover, labels paired with inputs, works with one hand.
