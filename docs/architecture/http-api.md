# HTTP API

All routes are served by the same Salvo router (TCP + QUIC listeners and the optional loopback listener).

> See also: [Architecture](architecture.md) · [README](../../README.md)

| Method | Path | Notes |
|---|---|---|
| `GET` | `/` | Phone web UI (`assets/index.html`, no-store) |
| `GET` | `/api/health` | `{ok, transports, grpc_web}` + `x-http-version` |
| `POST` | `/api/register` | `{username, password}` → creates account folder |
| `POST` | `/api/register` | `{username, password}` → `{ok, slug, token, folder}` (+ `HttpOnly` cookie); rate-limited |
| `POST` | `/api/login` | `{username, password}` → `{ok, slug, token, folder}` (+ `HttpOnly` cookie) |
| `POST` | `/api/logout` | revoke the caller's session token / cookie |
| `GET` | `/api/me` | current session account `{ok, slug, username, folder}` |
| `GET` | `/api/files` | own account; `?all=1` (any logged-in user or loopback) returns every account's files with `device`; items include `taken_at` (EXIF DateTimeOriginal, UTC) and `duration_sec` (video) when probed |
| `GET` | `/api/download/{stored_as}?device=&inline=1` | Range/206 streaming, correct MIME, inline or attachment |
| `POST` | `/api/upload` | multipart fallback (Bearer token or loopback `X-Device`; fields `category`, `source`, `hash`; max 2 GB) |
| `DELETE` | `/api/files/{stored_as}` | soft-delete to Bin (account must match the token; loopback may name any) |
| `POST` | `/api/bin` | JSON `{names:[stored_as]}` bulk move to Bin |
| `GET` | `/api/bin` | bin list with `days_left` |
| `POST` | `/api/bin/{id}/restore` | restore from Bin |
| `DELETE` | `/api/bin/{id}` | purge permanently |
| `GET` | `/api/bin/{id}/preview` | inline preview bytes |
| `GET` | `/api/duplicates` | grouped duplicate report |
| `GET` | `/api/accounts` | loopback-only account summary |
| `GET` | `/api/server/info` | loopback-only server info + accounts |
| `GET` | `/api/search` | `?q=&device=&all=1&kind=all\|photos\|videos\|documents\|audio&limit=` — semantic + lexical search (`mode`: `hybrid`/`lexical`/`filename`); `device` and `kind` also accept comma-separated multi-select lists (any match); `place=` filters to one or more place keys (`place=georgia`) |
| `POST` | `/api/search/voice` | `?device=&all=1&kind=` — `audio/wav` body (≤ 2 MB) → `{transcript, results, mode}` |
| `GET` | `/api/search/status` | public: model states (`ready`/`missing`/`invalid`/`downloading`) + index counts |
| `GET` | `/api/search/models` | loopback-only: model manifest, installed state, progress, models folder, owned flag |
| `POST` | `/api/search/models/{id}/download` | loopback-only: start a model download (embed-gguf/embed/rerank/asr; honours per-model repo URL) |
| `POST` | `/api/search/models/{id}/cancel` | loopback-only: cancel an in-progress download (keeps `.part` for resume) |
| `GET`/`POST` | `/api/search/settings` | loopback-only: indexing toggle, mirror `hf_base_url`, per-model `dir` / `repo_url`, external endpoints (`role`=embed/rerank/asr, `base_url`, `ext_model`) |
| `POST` | `/api/search/external/test` | loopback-only: probe an OpenAI-compatible `base_url` (reachability + embeddings) |
| `GET` | `/api/faces?hash=` | faces in one photo with label/recognized/tagged + bbox (auth) |
| `POST` | `/api/faces/tag` | `{hash, index, name}` — tag a face; empty name clears (auth) |
| `GET` | `/api/faces/crop?hash=&index=` | JPEG face thumbnail (auth) |
| `GET` | `/api/geo?hash=` | coordinates + resolved place (city, country, label, key) for one photo/video (auth) |
| `GET` | `/api/geo/places?device=` | places in the visible library with counts and mean coordinates (auth) |
| `GET` | `/api/geo/near?lat=&lon=&radius_km=&device=` | files within the radius of a point (auth) |
| `GET` | `/api/faces/people` | named people with tagged/recognized counts (auth) |
| `DELETE` | `/api/faces/people/{id}` | remove a person and clear its tags (auth) |
| `POST` | `/api/search/forget` | loopback-only: remove one `hash` from the search index |
| `DELETE` | `/api/search/models/{id}` | loopback-only: remove a model (default models folder only) |
| `POST` | `/api/search/reindex` | loopback-only: clear the index and re-enqueue every file |
| `GET` | `/api/reels` | `?device=&all=1&limit=30&place=` — today's + recent (30-day window) reels over the shared family library (`place=` narrows to a place reel, `person=` to a person reel); `device=<slug>` narrows items to one account; stale (binned/deleted) items are dropped at serve time; each item carries `url` (`/api/download/<stored_as>?device=<slug>&inline=1`) |
| `GET` | `/api/reels/{id}` | one reel (`?device=&all=1`): items, `audio_url`, `mp4_url` when exported |
| `POST` | `/api/reels/{id}/save` | `{device, hash, stored_as}` fire-and-forget save event; saved items are moved to the front of the reel on the next generation (count desc) |
| `POST` | `/api/reels/{id}/remove` | `{device, stored_as}` — drops the item from this reel and hides it from reels for 90 days; library file untouched |
| `POST` | `/api/reels/{id}/restore` | Undo a removal: `{device, stored_as, item?}` |
| `GET`/`POST` | `/api/reels/{id}/audio` | POST `{source:"library"\|"online"\|"none", sha?/stored_as?, track_id?}` picks music (online = server-side download into `<reels>/audio/`); GET serves the picked track with Range/206 |
| `POST` | `/api/reels/{id}/export` | starts an MP4 render via external `ffmpeg` → `{ok:true,status:"rendering"}`, or `{ok:false,error:"ffmpeg not installed"}` |
| `GET` | `/api/reels/{id}/mp4` | exported `reel.mp4` with Range/206 while ready (`404 mp4 not ready`) |
| `POST` | `/api/reels/generate` | loopback-only: force generation now for today |
| `GET` | `/api/reels/music` | `?mood=&lang=&q=&offset=&limit=&device=` — `{uploaded:[library audio], suggested:[up to 40 mood/lang-rotated picks], all:[matching catalogue page], total, offset, limit}` for the reels music picker and the `/music` page. `lang` = hindi/bhojpuri/english (`all`/empty = every language); `q` matches title, artist, album or tags (case-insensitive). `limit` defaults to 100, max 500 (`limit=0` = all matches); `total` counts every match. `sort=popular\|title\|default` (popularity = archive.org baseline + 1000 per play by this account). Response also carries `curated` (six derived playlists with tracks), `updated_at` (catalogue scrape time) and per-track `popularity`/`plays` |
| `GET` | `/api/reels/music/{track_id}` | `/music` playable URL for a catalogue track: cache hit serves the stored copy with Range/206; on a miss the server relays the upstream stream immediately (Range forwarded), caches the complete file in `<reels>/audio/` once the stream ends cleanly, and refuses non-audio upstream responses with 502. `?download=1` serves an attachment with a `Title - Artist.ext` filename. 400 `online music disabled` when `allow_online_music` is false |
| `GET` | `/api/reels/music/all.zip` | `?ids=a,b,c` or `?lang=&q=&limit=` — bounded ZIP attachment (max 100 tracks): explicit `ids`, or the first `limit` (default 25, max 100) matching tracks, cached tracks first. Each missing track is downloaded into the cache once |
| `GET` | `/music` | standalone music player page (`assets/music.html`), YouTube Music style: top app bar (search, ZIP download, theme) + Photos/Music links, playlist chips (curated + user), home shelves (quick picks, Arijit Singh hits, English hits), language and sort chips, paged song list ("Load more") with popularity badges and art covers, bottom mini-player, full-screen now-playing sheet (seek, shuffle/repeat, add to playlist, add to reel, up next), per-track download and add-to-reel |
| `POST` | `/api/reels/music/play` | `{track_id, device?}` — records one play for the signed-in account (loopback may name the account in the body); returns `{ok, plays}` |
| `GET`/`POST`/`DELETE` | `/api/reels/music/playlists` | the account's playlists (`<dest>/reels/music-playlists.json`): GET `{playlists:[{id,name,count,tracks,track_ids,updated_at}]}` (track ids resolved against the catalogue); POST `{id?, name, track_ids}` creates/replaces; DELETE `?id=` removes one |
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

