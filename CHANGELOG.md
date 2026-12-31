# Changelog

All notable changes to Photo Sync are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
[Semantic Versioning](https://semver.org/).

## [Unreleased]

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

## [0.1.0] - 2026-12-30

### Added
- Initial Rust/Salvo file server with resumable chunked gRPC-Web uploads,
  QUIC/HTTP3, accounts, duplicate detection, 30-day bin, macOS desktop app.
