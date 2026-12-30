# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Stack

Rust server (Salvo) + static HTML/CSS/JS frontend, no build step. Native Rust CLI client (`fsclient`) for QUIC/gRPC/HTTP negotiation tests.

## Users

Family members on personal phones syncing photos and documents over home Wi-Fi to one computer, plus the owner running the server on that computer. The phone user is non-technical, one-handed, and wants the task to just work.

## Product Purpose

Copy photos, screenshots, downloads, and documents from a phone to a computer on the same Wi-Fi network, with each device landing in its own folder on the computer. Success: a family member opens a LAN URL, logs in with their device name and a 4-digit PIN, picks what to sync (photos, PDFs, documents, etc.), and the files arrive in that device's folder without setup or app installs.

## Positioning

Zero-install browser sync over the local network with per-device folders, content-addressed dedupe, and a transport ladder (QUIC/HTTP3 for the native client, gRPC streaming and gRPC-Web for native and browser, plain HTTP as final fallback) all served from one small Rust binary.

## Operating Context

Home Wi-Fi, modern mobile browsers (Android Chrome/Samsung Internet, iOS Safari), phones with camera roll, screenshots, Bluetooth/downloads, documents. Computer runs a single binary and prints the LAN URL. Files are stored under `<dest>/<device>/files/`.

## Capabilities and Constraints

- No real authentication: device login is a name plus a 4-digit PIN stored per device; it names the folder but does not protect access.
- Per-device folders: each device name maps to its own folder and transfer index.
- File picker supports source categories (Camera & Photos, Bluetooth, Screenshots, Downloads, Documents, Videos, Everything) with extension filters, plus direct type filters (photos, videos, documents, PDFs, all files).
- Content-addressed storage (SHA-256) with dedupe per device/source; resending is skipped.
- Streaming uploads/downloads; large files must not be buffered fully in memory.
- Transport: QUIC (HTTP/3, native client), gRPC/gRPC-Web streaming, HTTP multipart fallback.
- Undecided: retention/cleanup policy on the computer; multi-user auth.

## Brand Commitments

None established. Voice: plain, friendly, family-readable.

## Evidence on Hand

Real device available for verification: Samsung SM-S921B (Android 17) on the same Wi-Fi, with photos in `/sdcard/DCIM/Camera`; also `index.html` (previous single-page UI) as evidence of the first iteration.

## Product Principles

- One screen, one obvious action: log in, pick, start.
- Every device is a first-class citizen with its own folder.
- Plain language over protocol names; show the transport only as status.
- Never lose or duplicate a file; resync is safe.
- Works on a phone before it works on a desktop.

## Accessibility & Inclusion

Large tap targets (≥44px), readable contrast on phone outdoors, no reliance on hover, labels paired with inputs, works with one hand.
