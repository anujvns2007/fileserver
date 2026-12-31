# Development

Build, test, scripts and source map.

> See also: [Architecture](architecture.md) · [HTTP API](http-api.md) · [README](../../README.md)

```bash
cargo test                              # unit + integration: store/auth/bin/chunks, search & faces (model-gated tests #[ignore])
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
| `src/search/mod.rs` | `SearchEngine`: config, status, worker queue, search/voice, face backfill + person search |
| `src/search/models.rs` | Model manifest (embed-gguf, embed, rerank, asr, faces), pinned revisions/sha256, downloader |
| `src/search/faces.rs` | buffalo_l SCRFD detection + ArcFace embeddings, `FaceStore` (`faces.jsonl`/`people.json`), tagging/matching, face crops |
| `src/search/index.rs` | Append-only `search/index.jsonl` and in-memory vectors |
| `src/search/extract.rs` | Text/image/PDF/DOCX/audio/video extraction to chunks |
| `src/search/embed.rs`, `embed_llama.rs` | EmbeddingGemma-2 ONNX and llama.cpp GGUF text+vision embedders |
| `src/search/rerank.rs` | MiniLM cross-encoder reranker |
| `src/search/asr.rs`, `audio.rs` | TinyASR wrapper and Symphonia audio decode to 16 kHz mono |
| `src/search/rank.rs` | Hybrid lexical + cosine fusion, dedupe, top-K |
| `src/search/settings.rs`, `external.rs` | Per-model source overrides (folder/HF repo/external endpoint) and OpenAI-compatible client |
| `src/bin/deskapp.rs` | Desktop shell, config persistence, IPC, child process management, drag-drop, cert ops |
| `src/bin/fsclient.rs` | Native CLI client (register/login/list/upload) |
| `assets/index.html` | Phone UI: login, upload card, library, bin, duplicates, themes, viewers |
| `assets/photo-editor.js` | Shared photo viewer/editor |
| `desktop/index.html` | Desktop dashboard UI |
| `icons/`, `assets/icon-*.png`, `assets/favicon.svg` | App logo and platform icons |

---

