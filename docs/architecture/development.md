# Development

Build, test, scripts and source map.

> See also: [Architecture](architecture.md) · [HTTP API](http-api.md) · [README](../../README.md)

```bash
cargo test                              # 12 unit tests: slug/filename, login/migration, dedupe, bin, chunks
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
| `src/bin/deskapp.rs` | Desktop shell, config persistence, IPC, child process management, drag-drop, cert ops |
| `src/bin/fsclient.rs` | Native CLI client (register/login/list/upload) |
| `assets/index.html` | Phone UI: login, upload card, library, bin, duplicates, themes, viewers |
| `assets/photo-editor.js` | Shared photo viewer/editor |
| `desktop/index.html` | Desktop dashboard UI |
| `icons/`, `assets/icon-*.png`, `assets/favicon.svg` | App logo and platform icons |

---

