# Changelog

All notable changes to Photo Sync are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Daily memory reels: each day the shared family library is gathered into up
  to 3 themed reels (`<date>-<theme>`, "Saturday · Beach trip"), played as a
  fullscreen story on the phone with progress bars, swipe/tap navigation,
  captions, a music picker (uploaded audio, suggested catalogue track, or none),
  Save / Save all, and Remove with Undo (hidden from this and future reels for
  90 days; library file untouched). Music catalogue `assets/reels-music.json` is
  editable and downloaded server-side once when picked into `<dest>/reels/audio/`;
  optional MP4 export when `ffmpeg` is installed; desktop Overview "Today's
  reels" card + Settings → Reels & music; flags `--no-reels`, `--reels-dir`.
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
