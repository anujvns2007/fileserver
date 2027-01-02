# Photo Sync — Consolidated Requirements & Progress Record

Date: 2026-12-31
Status: Living document — records every requirement delivered and its verification.

## Product summary

LAN photo/file sync: phone browser → computer. One Rust binary (`fileserver`)
serves the phone UI, APIs, gRPC/gRPC-Web and QUIC; a small desktop shell
(`deskapp`, wry + tao) gives the operator a single-click app (macOS .dmg,
Linux AppImage script). Native CLI `fsclient` negotiates QUIC → gRPC → HTTP.

## Requirement history (delivered)

### Core server (2026-12-30)
| # | Requirement | Status | Where / verification |
|---|---|---|---|
| 1 | Rust/Salvo server; HTTP/1.1 + h2c + gRPC-Web (TCP), HTTP/3/QUIC (UDP) on one port | done | `src/main.rs`, `src/http_api.rs`; `tests/transport_api.rs` (`health_over_http_and_quic`) |
| 2 | Per-device folders + device name/PIN login | done, later replaced by accounts | `src/store.rs` |
| 3 | Resumable + parallel chunked uploads (2 MB chunks, 3 workers, idempotent retries, completed-session cache) | done | `Store::upload_chunk`; `grpc_web_chunked_resumable_upload`, `parallel_uploads_through_dropping_proxy`; real Samsung Wi-Fi cut resume (`Retry 30.jpg at 2.0 MB`) |
| 4 | Dedupe by SHA-256 | done | `Store::record` |
| 5 | HTTP multipart streaming fallback | done | `src/multipart.rs`; `multipart_upload_and_device_isolation` |
| 6 | Native CLI `fsclient` (QUIC → gRPC → HTTP ladder; register/login/upload/list) | done | `src/bin/fsclient.rs`; manual run on all 3 transports |
| 7 | Web UI (login + stat grid + source chips + type filters + progress) | done; refreshed since | `assets/index.html` |
| 8 | Real device verification: Samsung SM-S921B (Android 17), iPhone 15 (iOS 27, WDA at 192.168.70.47:8100) | done | screenshots + logs; Android needs `ACCESS_LOCAL_NETWORK` grant |

### Accounts & security model
| # | Requirement | Status | Notes |
|---|---|---|---|
| 9 | Register / login with username + password (replaces device name + PIN) | done | `/api/register`, `/api/login`; passwords SHA-256 hex in `devices.json`; legacy PIN records migrate (PIN becomes password) |
| 10 | Each account keeps one folder `<dest>/devices/<slug>/files/` | done | legacy Samsung `Samsung S24` PIN 4321 migrated |
| 11 | No real auth by design (LAN only); admin routes localhost-only | done | `is_loopback` guard on `/api/accounts`, `/api/server/info`, `/api/admin/*`, `/api/qr` |

### Transport & HTTPS
| # | Requirement | Status | Notes |
|---|---|---|---|
| 12 | HTTPS with a browser-trusted certificate, no phone-side install (client only types URL) | done | `*.my.local-ip.co` wildcard cert from local-ip.co (GlobalSign), `certs/`; URL `https://<ip-dashed>.my.local-ip.co[:port]`; default port 443 |
| 13 | Chrome negotiates HTTP/3 (QUIC) over HTTPS | done (`QUIC · gRPC-Web` badge on Chrome, iPhone, Samsung); `alt-svc: h3` | server sends `x-http-version` on gRPC replies so Safari can show it |
| 14 | Cert renewal script + hot reload, no restart | done | `scripts/renew-cert.sh`; `quic::cert_reload_stream` watches cert mtimes (~10 s), `tls config changed` logged |
| 15 | HTTP Range (206) for video streaming/seeking | done | `download_handler`: `Range`, `Accept-Ranges`, `Content-Range` |

### Phone browser UI (`assets/index.html`)
| # | Requirement | Status | Notes |
|---|---|---|---|
| 16 | Source categories + type filters; Android uses system picker (individual photos); folder walk for `+ Add folder…`; iOS photo picker (PHPicker, no permission wall) | done | `isAndroid` branch; iOS PHPicker verified |
| 17 | Per-file progress list + "N of M files sent" + overall bar with in-flight bytes + speed | done | verified on Samsung `2/3 → 3/3` |
| 18 | File browser: thumbnails row list, tap opens viewer (photo / video / PDF-iframe / text / download prompt) | done | Files tab |
| 19 | Files / Duplicates / Bin tabs; Duplicates = server-side report (×N, first from user, copies from other devices); Bin = 30-day retention with Restore / Delete permanently | done | `/api/duplicates`, `/api/bin*` |
| 20 | Kind sections All / Photos / Videos / Documents + per-user filter chips (All users / each user) | done | `/api/files?all=1` |
| 21 | UI redesign: no horizontal overflow at 390px, calmer upload card (numbered steps, scrollable chip rows), icon refresh | done (this change) | verified `scrollWidth == 390` |

### Desktop app (`desktop/index.html`, `src/bin/deskapp.rs`, `dist/PhotoSync.dmg`)
| # | Requirement | Status | Notes |
|---|---|---|---|
| 22 | Single-click desktop app: wry+tao shell spawning `fileserver`, auto-start on launch; macOS `.dmg` (`scripts/build-dmg.sh`), Linux AppImage script | done | `open dist/PhotoSync.app` → server on 443 + local HTTP loopback 44790 |
| 23 | Operator UI: Overview (status pill, Start/Stop, sync URL, QR with "scan with your phone camera", accounts), Files, Duplicates, Bin, Settings (folder picker, port, certs) | done | IPC: status/start_server/stop_server/pick_folder/copy/open_url/delete_file/save_file/bin_list/bin_restore/bin_purge/admin_files/duplicates/qr |
| 24 | QR code for URL (`/api/qr` SVG, IPC-routed) | done | scanned URL fixed after bundling `assets/index.html` |
| 25 | Viewers: photo (rotate/zoom/brightness/contrast/save JPEG copy), video (capture frame, trim via MediaRecorder, mute), documents (PDF/HTML iframe, text editor save) | done | `/api/admin/save`; photo/doc verified in headless Chrome; video plays on Samsung + iPhone |
| 26 | Video aspect ratio fixed (object-fit: contain) + Range streaming on mobile | done | verified on Samsung (vw 1080 vh 1920) and iPhone (plays, portrait) |
| 27 | Duplicate detection across accounts (same photo from another device/account reported, no second copy) | done | `Store::duplicates()`, `duplicates.json`; unit + live tests |
| 28 | Bin: delete moves to `<dest>/.bin/`, 30-day retention, Restore until expiry, permanent delete, hourly + startup purge, days-left | done | `delete_moves_to_bin_and_can_be_restored`, `bin_purge_removes_permanently`, `expired_bin_items_are_purged` |
| 29 | Files view: kind tabs + user tabs (desktop) | done | screenshots via headless Chrome |
| 30 | Bundled app serves phone UI (`assets/index.html` included in `.app`) | done | `PhotoSync.app/Contents/Resources/assets/` |

### Engineering practice
| # | Requirement | Status | Notes |
|---|---|---|---|
| 31 | Specs + superpowers plans kept in `docs/superpowers/{specs,plans}` | done | 4 spec files + plans |
| 32 | Impeccable design workflow (PRODUCT.md, DESIGN.md, review, detector 0 findings) | done | cream-palette exception documented; theme now indigo |
| 33 | Tests: 9 store unit + 5 integration + bin tests (12 unit total) | passing | `cargo test -- --test-threads=1` |
| 34 | Improvement plans (desktop + browser) created in parallel for review | done | `docs/superpowers/plans/2026-12-31-desktop-improvement-plan.md` (37 KB, 17 tasks), `docs/superpowers/plans/2026-12-31-browser-improvement-plan.md` (61 KB, 17 tasks) |
| 35 | UI redesign pass: mobile overflow fixed at 390px (scrollWidth 390), calm numbered upload steps (1 Choose photos → scroll chips, 2 Only show → scroll chips), icon-only refresh, tabs with counts | done (this change) | headless Chrome 390×844 audit |

### AI search (2026-12-31)
| # | Requirement | Status | Where / verification |
|---|---|---|---|
| 36 | In-process semantic search over photos/videos/audio/documents (EmbeddingGemma-2 q4 text+vision 256-d, MiniLM-L6 reranker, TinyASR English+Silero VAD) | done | `src/search/*`; `tests/search_api.rs`; live e2e: "a cat" → `cats_photo.jpg` (hybrid), spoken WAV "find photos of a cat" → transcript + `cats_photo.jpg`, transcribed m4a "mangoes at the market" → `voice_note.m4a` with timestamps |
| 37 | Voice search via browser microphone (WebAudio → 16 kHz WAV → `/api/search/voice`) on phone and desktop | done | `assets/index.html` `#mMicBtn`, `desktop/index.html` `#micBtn`; `POST /api/search/voice`; desktop WKWebView mic capture unverified on macOS |
| 38 | Models are a folder, not bundled: on-demand download (sha256 pinned), external `--models-dir`, `sources.json` mirror base, removable only in the app-owned default folder | done | `src/search/models.rs`; Settings → Search & AI card; degraded filename search when models missing |
| 39 | Background worker indexes new uploads and backfills existing files; append-only `<dest>/search/index.jsonl`; two-stage extract→embed so partial work is kept | done | `SearchEngine::process/backfill`; worker test with empty models dir |
| 40 | Search API + CLI flags `--models-dir`, `--no-search`; kinds photos/videos/documents/audio; bin-excluded results | done | `/api/search*` routes in `http_api.rs`; `tests/search_api.rs` (11 tests) |
| 41 | Privacy / index control: per-file Forget (`POST /api/search/forget`, desktop search-row button) and global indexing toggle (`GET/POST /api/search/settings`, persisted to `<dest>/search/settings.json`) | done | `SearchIndex::remove`; `SearchEngine::forget/set_indexing_enabled/load_settings`; `desktop/index.html`; unit test `indexing_toggle_and_forget`; integration test `settings_mirror_and_forget_endpoints` |
| 42 | Model management polish: download Cancel button (keeps `.part`, next download resumes), error/resumed hints, `sources.json` mirror field in Settings | done | `models::download` cancel predicate; `POST /api/search/models/{id}/cancel`; `SearchEngine::mirror_url/set_mirror_url`; `desktop/index.html` Search & AI card |
| 43 | llama.cpp GGUF embedding is the default backend (ONNX is the CPU fallback); model list shows the default first | done | `src/search/models.rs` (embed-gguf first, labels), `src/search/embed.rs`; unit test `default_embedding_model_is_the_gguf_llama_cpp_one`; desktop Settings shows backend and Default pill |
| 45 | Production hardening: bearer session auth + HttpOnly cookie, account-pinned routes, security headers (CSP/nosniff/frame/referrer/HSTS), register rate limit, 2 GB multipart cap, streaming range downloads, fsync on metadata/index/settings, graceful SIGTERM/SIGINT shutdown, private file modes, log rotation, external endpoint API keys, fmt+clippy clean | done | `src/store.rs` (`new_token`, `slug_for_token`, `revoke_token`), `src/http_api.rs` (auth helpers, `SecurityHeaders`, `NamedFile`, `/api/me`, `/api/logout`), `src/main.rs` (shutdown), tests `bearer_token_auth_scopes_accounts`, `download_streams_ranges_and_uploads_cap_and_bin_auth` |
| 46 | Face tagging and recognition: detect faces (buffalo_l SCRFD + ArcFace ONNX), tag a face by name, recognize the same face in other photos, Faces header toggle (off by default per photo) showing face chips/overlays in phone and desktop viewers, person-name search, people list/delete | done | `src/search/faces.rs`, `SearchEngine::tag_face/search_person/faces_json/backfill_faces`, `/api/faces*`; tests `store_labels_explicit_tag_and_recognizes_known_face`, `buffalo_l_detects_and_recognizes_sample_faces`, `faces_endpoints_require_auth_and_handle_missing_model`; live check: tagging "Anuj" on lena.jpg auto-labelled resized lena_small.jpg (recognized:true) and search "Anuj" returned both |
| 47 | Multi-select filter dropdowns: Users and Types (All / Photos / Videos / Documents) are multi-select dropdowns on phone and desktop; search API accepts comma-separated `device` and `kind` values (any-match) | done | `assets/index.html` (`mKindSel`/`mUserSel`), `desktop/index.html` (`kindSel`/`userSel`), `src/search/rank.rs` (`Filters.devices/kinds`), `src/http_api.rs` (`search_filters`); tests `multi_select_kind_and_device_filters`, `search_multi_select_kind_and_device_filters` |
| 48 | Geo metadata + location search + place memory reels: extract coordinates (EXIF GPS, XMP, QuickTime ©xyz/ISO6709 atoms incl. Samsung Motion Photos), offline reverse-geocoding (bundled GeoNames cities + Natural Earth borders), `<dest>/search/geo.jsonl`, place text into embedding & `place:` badges, `/api/geo`, `/api/geo/places`, `/api/geo/near`, `?place=` search and reels filter, rolling "<Place> memories" reels, library Places multi-select (phone + desktop) | done | `src/search/geo.rs`, `assets/geo/`, `SearchEngine::geo_places/geo_near/index_geo_for/backfill_geo`, `reels::generate_place_reels`, `tests/search_api.rs::geo_endpoints_and_place_filter`; live check on 48 real Samsung Motion Photos: 25 Tbilisi, 12 Ts'khinvali, 6 Gori (Georgia), 5 UAE |
| 49 | Media metadata & HEIC & person reels: EXIF DateTimeOriginal + video duration probed at upload into `<dest>/media.jsonl` (background backfill), reels bucket by taken day (inside window) and items carry `duration_sec` (player + MP4 export cap), HEIC/HEIF decoded via macOS ImageIO (thumbnails, vision embedding, faces, geo, taken_at), rolling "<Name>'s memories" person reels with `?person=` filter, Taken sort on phone/desktop | done | `src/media.rs`, `Store::media_meta/media_meta_for_stored/media_meta_missing`, `reels::generate_person_reels`, `reels::select::day_for`, `tests/search_api.rs::taken_at_duration_and_heic_thumbnail_from_metadata`; live check: real JPEG/HEIC `taken_at=2026-12-23 11:14:51`, real MP4 `duration_sec=44.23`, HEIC thumb 120×160 JPEG |
| 50 | Video visual search & thumbnails: one representative frame per video (10% in, ≤1.5 s; macOS AVFoundation via objc2-av-foundation, ffmpeg fallback on other platforms) embedded as a `frame` vision chunk (`in video` badge), cached under `<dest>/search/frames/`, served as `/api/thumb` JPEG, used for face detection/backfill on videos, phone/desktop cards show the frame (icon fallback), start/after-model-change backfill for existing videos | done | `src/media.rs` (`video_frame`, `video_frame_macos`, `video_frame_ffmpeg`, `frame_time`), `src/thumbs.rs` (`render_video_jpeg`), `SearchEngine::{frame_path_for,attach_frame_to_record,backfill_video_frames}`, `tests/search_api.rs::video_frame_chunk_search_and_thumbnail`; live: real MP4 frame 90×160, `outdoor video` hybrid hit 0.41 with `in video` badge |
| 44 | External model capability: point each model at an existing folder on disk, download from a user-supplied Hugging Face repo URL, run against an external OpenAI-compatible inference server (embed/rerank/asr), `--hf-base-url` mirror flag | done | `src/search/settings.rs`, `src/search/external.rs`, `src/search/embed.rs` (ExternalEmbedder), `src/search/models.rs` (`parse_repo_url`, `model_state_in`), `POST /api/search/settings`, `POST /api/search/external/test`; tests: `openai_compatible_embed_rerank_asr_roundtrip`, `parse_repo_url_handles_repo_tree_and_resolve_urls`, `settings_model_dir_repo_and_external_endpoint`; desktop Settings card |

### Daily memory reels (2026-12-31)
Spec: `docs/superpowers/specs/2026-12-31-memory-reels-design.md` (R1–R14). Plan:
`docs/superpowers/plans/2026-12-31-memory-reels-plan.md` (Tasks 1–9). Reels routes in
`src/http_api.rs`; engine `src/reels/{mod,select,store,music,export}.rs`; phone `assets/index.html`;
desktop `desktop/index.html` + `src/bin/deskapp.rs`.

| # | Requirement | Status | Where / verification |
|---|---|---|---|
| 45 (R1) | Daily automatic reels: a day splits into up to 3 themed reels (≥3 items each; quiet day → 1 reel), generated server-side | done | `ReelsEngine` worker (upload wake, 15-min timer, `POST /api/reels/generate`); `reels::select::tests::{two_themes_give_two_reels, two_items_yield_no_reel, per_day_one_takes_largest_theme_only}`; `tests/reels_api.rs::upload_wakes_worker_to_generate` |
| 46 (R2) | Reel context: date, `Weekday · Theme` title, tags; no index → one "Weekday · N memories" reel | done | `select::tests::{titles_and_subtitles, ten_untagged_items_fall_back_to_day_reel, non_ascii_theme_slug_falls_back_to_day_and_names_preserved}`; `reels::tests::search_tags_split_themes_and_set_captions` |
| 47 (R3) | Selection excludes binned, duplicates, removed and recently used items | done | `select::tests::{non_media_items_are_ignored, per_day_zero_and_duplicate_items}`; `reels::tests::{non_media_duplicates_and_binned_files_are_excluded, removed_item_is_excluded_on_regeneration, used_items_respected_unless_day_has_fewer_than_4_fresh, duplicate_sighting_across_accounts_not_included_twice}`; serve-time filter in `visible_reel` (integration test bins an item → gone from `GET /api/reels/{id}`) |
| 48 (R4) | Stable deterministic selection for a day | done | `select::tests::{deterministic_item_order, assignment_is_order_independent}`; `reels::tests::regeneration_preserves_picked_audio` |
| 49 (R5) | Phone story player: fullscreen, progress bars, auto-advance 3.5 s/photo, videos ≤ 8 s, tap/hold/swipe, captions | built; real-device play not performed in the sandbox (no iPhone WDA; Samsung browser check limited) — see task-9 report | `assets/index.html` Reels tab + `#reelOverlay` (story player); unit/API coverage via `tests/reels_api.rs`; needs a manual pass on Samsung Chrome + iPhone Safari |
| 50 (R6) | Save current item, Save all, Save reel video when MP4 ready | built; device save not verified on real phones | `assets/index.html` `#reelSave`, `#reelSaveAll`, `#reelSaveMp4` (shown when `mp4_url` present); `POST /api/reels/{id}/save` recorded (`reels_list_detail_remove_restore_and_music`) |
| 51 (R7) | Remove item + Undo; library file untouched; hidden 90 days | done | `ReelStore::remove_item/restore_item`; `store::tests::{remove_and_restore_item, is_removed_window_is_90_days, removed_items_persist_and_survive_reupsert}`; integration `reels_list_detail_remove_restore_and_music` |
| 52 (R8) | Music: uploaded audio + editable catalogue `assets/reels-music.json` + owner URLs, server-side download/cache, attribution, picker, none | done (bundled catalogue scraped with `scripts/scrape-music.py`: ~7,500 tracks at >= 256 kbps — Hindi film hits from archive.org "Best of ... Bollywood Songs" (PD Mark), English public-domain/CC0 Popular Jazz Archive recordings, CC BY 4.0 Bhojpuri hits — search + paging + sort + popularity + curated and user playlists + shuffle/repeat on `/music`; ← Photos link at the top; weekly GitHub Action refreshes the catalogue (`updated_at` shown on the page, server picks it up without restart); original 10 open-licensed tracks — Public Domain / CC0 / CC BY-SA — including Hindi, Bhojpuri and English; separate **`/music` page** (`assets/music.html`, linked from the phone **Music** tab) with generated thumbnail covers, play/pause, prev/next, seek bar, Media Session, language filter, per-track download (`Title - Artist.ext`), **Download all as ZIP** and add-to-reel; playback streamed through on first play and cached complete; verified live against archive.org/Wikimedia in headless Chrome — audio plays, duration loads, pause/resume/next work) | `src/reels/music.rs` + 18 unit tests; `GET /api/reels/music?lang=` (returns `suggested` + `all`), `GET /api/reels/music/{track_id}` (stream-through relay + Range/206, `?download=1`), `GET /api/reels/music/all.zip?lang=`, `GET /music`, `POST/GET /api/reels/{id}/audio`; integration `music_track_streams_with_range_and_downloads_as_attachment`, `music_track_aborted_client_still_caches_complete_file`, `music_track_refused_when_online_music_disabled`, `music_page_is_served_with_player_and_thumbnails`, `music_all_zip_bundles_every_catalogue_track`, `music_uploaded_is_filtered_by_device` |
| 53 (R9) | Optional MP4 export via ffmpeg, non-blocking, clear error when missing; story player full experience | error path verified; render path untested (no `ffmpeg` on this machine) | `src/reels/export.rs`; `reels::tests::export_without_ffmpeg_errors_before_touching_disk`; integration asserts `{ok:false,"ffmpeg not installed"}`; `GET /api/reels/{id}/mp4` Range handler |
| 54 (R10) | Shared family library by default (`all=1`), `device=` narrows; admin config loopback-only | done | `reels_list_handler`/`visible_reel`; integration `device` filter + 404 for unknown device, `GET/POST /api/admin/reels/config` loopback guard + partial update |
| 55 (R11) | Reels pruned after 30 days; library untouched | done | `store::tests::prune_drops_old_reels_and_old_used`; serve window `reel_in_window`; integration `reels_outside_30_day_window_are_not_served` |
| 56 (R12) | Desktop Settings "Reels & music" + Overview "Today's reels" card | built; desktop build passes, real window not launched in sandbox | `desktop/index.html`, `src/bin/deskapp.rs` IPC `reels_list/reels_config_get/reels_config_set/reels_generate/reels_export/reels_status` |
| 57 (R13) | No regressions; worker thread (no blocking) | done | full `cargo test -- --test-threads=1`: 165 passed, 0 failed, 7 ignored (model-gated) |
| 58 (R14) | `POST /save` reports back and boosts the item in later reels | done (fix round 1) | `ReelStore::record_save`/`saved_counts`; `ReelsEngine::generate_once` stable-sorts each reel's items saved-first (count desc, original order kept) → saved 3× item is first on regeneration; `reels::tests::saved_item_moves_to_front_on_regeneration`, `store::tests::saved_counts_returns_snapshot`; `reels_list_detail_remove_restore_and_music` posts `/save` |

## Known limits / open items
- Authentication: bearer session tokens + HttpOnly cookie (register/login, account-pinned routes); admin/model endpoints loopback-only. Library reads/writes are shared across accounts (family library).
- Video trim uses MediaRecorder → `.webm` (no ffmpeg transcode); HEIC display depends on platform decoder.
- Face model (buffalo_l, ~190 MB, InsightFace non-commercial research license) is optional and downloaded like other search models; face backfill scans photos sequentially in the background after startup, and HEIC/video frames are not scanned.
- Wildcard cert expires 2027-07-03; `scripts/renew-cert.sh` (cron monthly) rotates it.
- Linux AppImage script is provided but untested (needs Linux + appimagetool).
- Phone page uses gRPC-Web over HTTPS (HTTP/3 negotiated by browser where available); QUIC direct is used by native CLI.
- AI search: models (~375 MB English) are not bundled — download in Settings → Search & AI or point `--models-dir` at an existing folder. Video is searchable by spoken words + filename only (no visual frame embedding). HEIC photos are filename-only. First backfill after installing models runs sequentially (minutes for large libraries). Desktop microphone capture inside WKWebView on macOS is unverified; the phone browser is the primary voice surface.

## Verification artifacts (in /tmp during session, not committed)
- `mobile_files_list.png`, `mobile_viewer_img.png`, `mobile_bin.png`, `mobile_kind_user.png`,
  `samsung_video.png`, `iphone_video_playing.png`, `desktop_qr2.png`, `viewer_photo.png`,
  `audit_mobile_full.png`, `redesign_mobile_full.png`, `redesign_mobile_top2.png`, `audit_desktop.png`.
