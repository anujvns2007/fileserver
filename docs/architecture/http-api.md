# HTTP API

All routes are served by the same Salvo router (TCP + QUIC listeners and the optional loopback listener).

> See also: [Architecture](architecture.md) · [README](../../README.md)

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
| `GET` | `/api/search` | `?q=&device=&all=1&kind=all\|photos\|videos\|documents\|audio&limit=` — semantic + lexical search (`mode`: `hybrid`/`lexical`/`filename`) |
| `POST` | `/api/search/voice` | `?device=&all=1&kind=` — `audio/wav` body (≤ 2 MB) → `{transcript, results, mode}` |
| `GET` | `/api/search/status` | public: model states (`ready`/`missing`/`invalid`/`downloading`) + index counts |
| `GET` | `/api/search/models` | loopback-only: model manifest, installed state, progress, models folder, owned flag |
| `POST` | `/api/search/models/{id}/download` | loopback-only: start a model download (embed-gguf/embed/rerank/asr; honours per-model repo URL) |
| `POST` | `/api/search/models/{id}/cancel` | loopback-only: cancel an in-progress download (keeps `.part` for resume) |
| `GET`/`POST` | `/api/search/settings` | loopback-only: indexing toggle, mirror `hf_base_url`, per-model `dir` / `repo_url`, external endpoints (`role`=embed/rerank/asr, `base_url`, `ext_model`) |
| `POST` | `/api/search/external/test` | loopback-only: probe an OpenAI-compatible `base_url` (reachability + embeddings) |
| `POST` | `/api/search/forget` | loopback-only: remove one `hash` from the search index |
| `DELETE` | `/api/search/models/{id}` | loopback-only: remove a model (default models folder only) |
| `POST` | `/api/search/reindex` | loopback-only: clear the index and re-enqueue every file |
| `GET` | `/api/reels` | `?device=&all=1&limit=30` — today's + recent (30-day window) reels over the shared family library; `device=<slug>` narrows items to one account; stale (binned/deleted) items are dropped at serve time; each item carries `url` (`/api/download/<stored_as>?device=<slug>&inline=1`) |
| `GET` | `/api/reels/{id}` | one reel (`?device=&all=1`): items, `audio_url`, `mp4_url` when exported |
| `POST` | `/api/reels/{id}/save` | `{device, hash, stored_as}` fire-and-forget save event; saved items are moved to the front of the reel on the next generation (count desc) |
| `POST` | `/api/reels/{id}/remove` | `{device, stored_as}` — drops the item from this reel and hides it from reels for 90 days; library file untouched |
| `POST` | `/api/reels/{id}/restore` | Undo a removal: `{device, stored_as, item?}` |
| `GET`/`POST` | `/api/reels/{id}/audio` | POST `{source:"library"\|"online"\|"none", sha?/stored_as?, track_id?}` picks music (online = server-side download into `<reels>/audio/`); GET serves the picked track with Range/206 |
| `POST` | `/api/reels/{id}/export` | starts an MP4 render via external `ffmpeg` → `{ok:true,status:"rendering"}`, or `{ok:false,error:"ffmpeg not installed"}` |
| `GET` | `/api/reels/{id}/mp4` | exported `reel.mp4` with Range/206 while ready (`404 mp4 not ready`) |
| `POST` | `/api/reels/generate` | loopback-only: force generation now for today |
| `GET` | `/api/reels/music` | `?mood=&device=` — `{uploaded:[library audio], suggested:[catalogue tracks]}` for the music picker |
| `GET`/`POST` | `/api/admin/reels/config` | loopback-only: `{enabled, per_day(2..3), music_sources, allow_online_music, export_mp4_auto, tz_offset_hours}`; POST is a partial update |
| `GET` | `/api/reels/status` | `{enabled, last_generated, reels_today, ffmpeg, worker_alive, per_day}` |
| `GET` | `/api/admin/files` | loopback-only all files (desktop) |
| `POST` | `/api/admin/save` | loopback-only base64 save (edited copies) |
| `POST` | `/api/admin/import` | loopback-only streaming import (drag-drop, Add files) |
| `GET` | `/api/qr?data=` | loopback-only QR SVG |
| `POST` | `/fs.Files/UploadChunk` | gRPC / gRPC-Web (`proto/fileserver.proto`) |
| `POST` | `/fs.Files/CancelUpload` | gRPC / gRPC-Web |
| `POST` | `/fs.Files/ListFiles` | gRPC / gRPC-Web |
| `GET` | `/favicon.svg`, `/icon-192.png`, `/icon-512.png`, `/apple-touch-icon.png`, `/photo-editor.js` | static UI assets |
| `GET` | `/manifest.webmanifest` | PWA manifest (install, share_target) |
| `GET` | `/sw.js` | Service worker: app-shell cache, offline fallback, share-target handler |
| `POST` | `/share` | Share-target fallback when no service worker intercepts (303 → `/?share_unsupported=1`) |

Reels notes: with `--no-reels` every `/api/reels*` route answers `503 {ok:false,error:"reels disabled"}`.
Reels are generated by a background worker (woken on upload, every 15 min, or `POST /api/reels/generate`),
kept 30 days, at most `per_day` per calendar day. Admin config and forced generation are loopback-only;
listing/detail/audio follow the Files scoping rule (`device=<slug>` or the default shared family view).
Removal only changes `reels/index.json` + `reels/memory.json` (90-day hide, restorable); items always
reference library files by `device` + `stored_as`.

gRPC messages: `UploadChunkRequest {device, upload_id, offset, final, category, source, name, mime, sha256, size, data}`,
`UploadChunkReply {ok, done, duplicate, stored_as, hash, received, error}`; `ListFiles` → files list.

---

