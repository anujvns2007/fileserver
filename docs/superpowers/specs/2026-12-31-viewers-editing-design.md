# Desktop Viewers + Editing — Design

Date: 2026-12-31
Status: Approved

## Intent

Make the desktop app useful for inspecting what arrived: open photos, videos and
documents from the Files table in an in-app viewer, do light photo/video edits,
and save the result back to the account folder (as a new file) or download it.

## Approach

Keep everything in the desktop webview (wry) — no new deps, no ffmpeg.

- **Routing media through the server**: `GET /api/download/{stored}?device=<slug>`
  currently returns `Content-Disposition: attachment` + octet-stream (download).
  Add `?inline=1` (localhost only) so `<img>`/`<video>`/`<iframe>` can display it.
- **Photo viewer**: full-screen overlay with `<canvas>`; toolbar: fit, zoom in/out,
  rotate 90°, brightness/contrast sliders, reset, **Save edited copy** (JPEG blob
  POSTed to `POST /api/admin/save` as a new file in the same account), Download.
- **Video viewer**: `<video controls>`; edit: trim in/out points (seconds)
  + mute + capture a frame to PNG. Trim/save uses `<canvas>` + `MediaRecorder`
  (webm) fallback message when unsupported; mute + frame capture always work.
- **Document viewer**: text/PDF/HTML in `<iframe>`/`<pre>`: PDF via iframe with
  inline, text files fetched as text, images inside docs via img; unknown
  binary → "download" prompt. Add simple text editing for `.txt`/`.md`/`.json`
  with Save.
- **New admin endpoint** `POST /api/admin/save` (localhost only):
  JSON `{device, name, mime, data_base64, category}` → `Store::record` from a
  temp file (so SHA-256 dedupe applies; edited file usually differs).
- **Duplicates unchanged.**

## Files

- `src/http_api.rs`: `inline=1` on download, `POST /api/admin/save`
- `desktop/index.html`: viewer overlay, edit toolbar, Files row click
- `src/bin/deskapp.rs`: IPC helper to read/write through `curl -k`

## Verification

- curl inline download of a jpg returns image/jpeg; admin/save writes new file.
- Headless Chrome render: open photo viewer over a live server, check canvas.
- Build dmg, relaunch app.
