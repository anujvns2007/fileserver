# Rust LAN File Server Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Rewrite the LAN photo/file sync server in Rust with Salvo, per-device folders + PIN login, gRPC/gRPC-Web/QUIC/HTTP transport ladder, and an impeccable-designed mobile UI.

**Architecture:** One Salvo server on port 8765: `TcpListener` (HTTP/1.1 + h2c via `http2-cleartext`) joined with `QuinnListener` (HTTP/3/QUIC on UDP) — same router, same handlers. gRPC and gRPC-Web are hand-implemented as Salvo routes with prost messages. A native Rust CLI (`fsclient`) negotiates QUIC → gRPC → HTTP. The browser page uses gRPC-Web (chunked unary calls) with HTTP multipart fallback.

**Tech Stack:** Rust 1.95+, salvo 1.3 (http1, http2, http2-cleartext, quinn, rustls, server-handle, ring), tokio 1.55, prost 0.14, protox 0.10, rcgen 0.14, sha2, uuid, serde_json, h3 0.0.9, h3-quinn 0.0.12, quinn 0.11.

**Spec:** `docs/superpowers/specs/2026-12-30-rust-fileserver-design.md`

## Global Constraints

- Port 8765 (TCP + UDP), `--port`, `--dest` (default `./uploads`), `--index` (default `assets/index.html`).
- Per-device storage `<dest>/devices/<slug>/files/<sha256[:12]>_<name>` and `<dest>/devices/<slug>/received.jsonl`; device registry `<dest>/devices.json`.
- Device slug: lowercase ASCII `[a-z0-9-]`, max 40 chars, fallback `device-<hash8>`; collisions get `-2`, `-3`.
- Login: `POST /api/login {device, pin}` — new name registers, existing name + matching PIN logs in, mismatch → 409. No tokens; every request carries `X-Device`.
- Dedupe: per device by SHA-256 alone; duplicate returns existing `stored_as`.
- Filenames: Unicode allowed, dangerous chars `[]/\\:*?"<>|` and control chars → `_`, max 200 chars.
- Chunked uploads: 2–4 MB chunks, `upload_id` session, `offset`, `final` flag; stale temp files swept at startup.
- Never buffer full uploads in memory (stream to `.tmp` file, hash while streaming).
- No real auth, no TLS trust requirements; self-signed cert generated at first start under `<dest>/certs/`.
- UI: Operate mode, family-friendly, ≥44px tap targets, plain language, transport shown only as a status badge.

## Review Focus

- A phone sends a 1 GB video: server memory must stay flat and the file must land intact (chunked gRPC-Web and multipart both stream to disk).
- A device name with spaces/emoji/accents: folder slug must be safe and unique; two devices with the same name must get different folders or a PIN check, never write into each other's files.
- Duplicate photo sent under a different source category: skipped, `stored_as` points at the existing stored name.
- Browser on Android Chrome over plain HTTP: gRPC-Web `UploadChunk` must work without CORS/HTTP2 issues, and if it fails the UI must silently switch to HTTP multipart.
- Resumed/retried chunk after a dropped Wi-Fi packet: same `upload_id` + `offset` must not corrupt the temp file.

---

### Task 1: Cargo scaffold + build pipeline

**Files:**
- Create: `Cargo.toml`, `build.rs`, `proto/fileserver.proto`, `src/main.rs`, `src/lib.rs`
- Test: `cargo test` compiles empty test binary

**Interfaces:**
- Produces: crate `fileserver` (bin `fileserver`), `proto::fs` module with prost messages.

- [ ] Create `proto/fileserver.proto` with the messages from Spec §7.4 (UploadChunkRequest/Reply, CancelUploadRequest/Reply, ListFilesRequest/Reply, FileInfo).
- [ ] `build.rs`: compile proto with `protox::compile(&["proto/fileserver.proto"], &["proto"])` → `prost_build::Config::new().bytes([".fs.UploadChunkRequest.data"]).compile_fds(fds)`; `println!("cargo:rerun-if-changed=proto/fileserver.proto")`. No server codegen needed (handlers are manual).
- [ ] `Cargo.toml`: workspace = no; `[lib]` name `fileserver`; two bins via `src/main.rs` (server) and `src/bin/fsclient.rs` (created Task 7). Dependencies: `salvo = { version = "1.3", default-features = false, features = ["http1","http2","http2-cleartext","quinn","rustls","server-handle","ring","server","matched-path"] }`, tokio `full`, prost 0.14, serde/serde_json, sha2, uuid `v4`, rcgen `pem`, tokio-util, futures-util, bytes, http 1, h3 0.0.9, h3-quinn 0.0.12, quinn 0.11, anyhow. Build-deps: protox 0.10, prost-build 0.14.
- [ ] Run `cargo build` (expect success; first build ~minutes).

### Task 2: Storage store (per-device folders, login, dedupe)

**Files:**
- Create: `src/store.rs`
- Test: `src/store.rs` `#[cfg(test)] mod tests`

**Interfaces:**
- Produces:
  - `pub struct Store { ... }` with `Store::open(dest: PathBuf) -> io::Result<Store>`
  - `fn slugify(name: &str) -> String`
  - `fn safe_filename(name: &str) -> Option<String>`
  - `Store::login(&self, device: &str, pin: &str) -> Result<DeviceLogin, LoginError>` (`DeviceLogin { slug, created: bool }`; `LoginError::PinMismatch`)
  - `Store::device_dir(&self, slug: &str) -> PathBuf` (`<dest>/devices/<slug>`)
  - `Store::record(&self, slug, tmp_path, sha256, name, category, source, size, mime) -> io::Result<RecordResult>` (`RecordResult { duplicate: bool, stored_as: String }`)
  - `Store::existing_hashes(&self, slug) -> Vec<String>`
  - `Store::list(&self, slug) -> Vec<FileEntry>` (`FileEntry { hash, name, category, source, size, mime, received, stored_as, exists }`)
  - `Store::sweep_tmp(&self) -> usize`
  - `Store::files_dir(&self, slug) -> PathBuf`

- [ ] Unit tests: slug of `"Ashish's S24 🔥"` → `ashesh-s-s24`-style ASCII slug (exact expected value `ashish-s-s24` after stripping); collision → `-2`; PIN mismatch → Err; duplicate record returns `duplicate=true` and existing `stored_as`; file bytes match on disk; `safe_filename("../a/b:c.jpg")` → `c.jpg`.
- [ ] Implement `devices.json` load/save (`HashMap<String, DeviceRecord { pin, slug, first_seen }>`), `received.jsonl` append-only with in-memory `HashSet<(String /*slug*/, String /*hash*/)>` loaded at open; `record` uses `tokio::fs::rename` (same volume) or copy+unlink fallback; file naming `<hash12>_<name>`.
- [ ] `cargo test store` passes.

### Task 3: HTTP routes — UI, health, login, streaming multipart upload, download, list

**Files:**
- Create: `src/http.rs`, `src/multipart.rs`
- Test: `src/http.rs` unit tests + `tests/http_api.rs` (spawn server on ephemeral port, raw TCP/curl tests)

**Interfaces:**
- Produces:
  - `pub fn router(store: Arc<Store>, index_path: PathBuf) -> salvo::Router`
  - `pub async fn write_json(res: &mut Response, status: StatusCode, value: serde_json::Value)`
  - `pub struct StreamMultipart` parser: `pub async fn stream_upload(req: &mut Request, tmp_dir: &Path, on_file: impl Fn(&Fields, &Path, &str /*sha*/ , u64)) -> Result<(), String>`

- [ ] Routes: `GET /` → index.html; `GET /api/health` → `{ok, files_dir, transports:["quic","grpc-web","http"], grpc_web:true}`; `POST /api/login` → 200 `{ok, slug, created}` or 409 `{ok:false,error:"pin"}`; `POST /api/upload` (multipart stream: fields `category,source,device,hash,size` + file part written to temp while hashing) → record → JSON like old API; `GET /api/download/{name}` (per device from `X-Device` header, or `?device=`); `GET /api/files` (per device from `X-Device`); `GET /api/received?source=` (per device); `POST /api/devices` optional not needed.
- [ ] Streaming multipart: incremental boundary scanning over `req.body_mut()` frames; file part chunks written to `store.tmp_path()` with `sha2::Sha256` updated per chunk; fields capped 64 KB; reject without `X-Device` with 400.
- [ ] Tests (`tests/http_api.rs`): health; login register + mismatch 409; upload 2 files (one duplicate) → disk files + JSON; download roundtrip incl. Unicode name; traversal `../devices.json` rejected; concurrent 3 uploads; device isolation (device A list doesn't show device B files).

### Task 4: gRPC + gRPC-Web routes (chunked unary)

**Files:**
- Create: `src/grpc.rs`
- Test: `src/grpc.rs` unit tests (frame encode/decode), `tests/grpc_api.rs` (hyper/h2c or reqwest against running server)

**Interfaces:**
- Produces:
  - `pub fn frame(msg: &impl prost::Message) -> Bytes` (5-byte header: 0x00 + u32 BE len + payload)
  - `pub fn decode_frames(buf: &[u8]) -> Result<Vec<(u8, Bytes)>, String>`
  - Routes `POST /fs.Files/UploadChunk`, `POST /fs.Files/CancelUpload`, `POST /fs.Files/ListFiles`.
  - Session map `Arc<Mutex<HashMap<(String upload_id), UploadSession>>>` with tmp path, bytes received, expected total, meta; `UploadChunk` appends at `offset` (offset must equal current temp length, else 409), verifies `sha256`/`size` on final, calls `Store::record`.

- [ ] gRPC content types `application/grpc`, `application/grpc+proto`, `application/grpc-web`, `application/grpc-web+proto`; response `grpc-status` trailer for HTTP/2/h3 (`Trailers` via `ResBody::channel()` / trailer frame), and for gRPC-Web-over-HTTP/1.1 append trailer frame `0x80 0x00 0x00 0x00 len` + `grpc-status: 0\r\n...` to the body; set `Access-Control-Expose-Headers: grpc-status, grpc-message`.
- [ ] Tests: single-chunk upload, multi-chunk upload (offsets 0, 2MB, ...), wrong offset 409, hash mismatch error, duplicate returns `duplicate=true`, cancel removes temp, ListFiles returns device files.
- [ ] Resumability semantics: if `offset < current temp length` and the chunk matches the already-written prefix range, treat as idempotent retry (return `received = current length`, `ok=true`); if `offset == current length`, append; if `offset > current length`, return 409 with `received` so the client rewinds. Test: send chunk at 0, then resend same chunk at 0 → same `received`, temp unchanged; append chunk at 2MB after a simulated gap → 409 `received=2MB`.

### Task 5: QUIC / HTTP/3 listener (Quinn) + cert generation

**Files:**
- Create: `src/quic.rs`, modify `src/main.rs`
- Test: `tests/quic_health.rs` (h3-quinn client GET `/api/health`)

**Interfaces:**
- Produces: `pub async fn ensure_cert(cert_dir: &Path) -> io::Result<(Vec<u8> /*pem cert*/, Vec<u8> /*pem key*/)>` using rcgen with SANs localhost + LAN IPs; `main` builds `RustlsConfig::new(Keycert::new().cert(pem_cert).key(pem_key))`, `TcpListener::new(addr).bind()`, `QuinnListener::new(tls.clone(), addr)`, `.join(tcp)`, serves `router`.

- [ ] Verify Salvo QUIC + TCP join compiles and serves: h3 client `GET /` and `GET /api/health` over QUIC, gRPC `UploadChunk` over QUIC.
- [ ] Print LAN URLs (same ipconfig/socket probing as old server) on startup.

### Task 6: Native CLI `fsclient`

**Files:**
- Create: `src/bin/fsclient.rs`
- Test: run manually against server; `cargo test` for negotiation helper

**Interfaces:**
- `fsclient --host 192.168.70.232 --port 8765 --device "Ashish S24" --pin 1234 upload <path...> [--category camera] [--source DCIM]`; `--transport auto|quic|grpc|http`; `list`.
- Negotiation: try QUIC h3 `/api/health` (TLS verify off, ALPN h3) → grpc over h2c → http; print chosen transport.

### Task 7: Frontend (impeccable)

**Files:**
- Create: `assets/index.html` (single file, inline CSS/JS), `.impeccable/surfaces/...` brief + direction contract, `DESIGN.md`
- Modify: none

**Interfaces:** served at `/`; uses `/api/login`, gRPC-Web `/fs.Files/UploadChunk`, `/api/upload` fallback, `/api/files`, `/api/download/{name}`.

- [ ] Follow impeccable: concept-seed surface round (3 dealt structures, code-led HTML sketches + decision page), user picks; write direction contract; build login + sync screens; capture first-viewport desktop+mobile; finish review; document DESIGN.md.
- [ ] Login: device name + 4-digit PIN (numeric keypad look), family-friendly, large targets.
- [ ] Sync: source category chips (Camera & Photos, Bluetooth, Screenshots, Downloads, Documents, Videos, Everything) + type filter row (Photos, Videos, Documents, PDFs, All files); folder picker `showDirectoryPicker` with `<input webkitdirectory>` fallback; chunked gRPC-Web upload with progress, transport badge, per-device folder path, received list with download links, resync dedupe.
- [ ] Resumable + parallel uploads (UI): 3 concurrent file workers; per-file `upload_id` persisted in localStorage with `received` offset; chunk size 2 MB; on failure retry backoff 0.5s→15s cap and resume from `received`; auto-fallback to `/api/upload` multipart only if gRPC-Web is unavailable (not per chunk); UI shows "Resuming…" and per-file progress.
- [ ] Verification of resilience: a small test proxy (`tests/drop_proxy` or a Node/Python script in `scripts/`) listens on 8766, forwards to 8765, and kills client sockets after N bytes / for T seconds; browser or `fsclient` uploads a 12 MB file through the proxy, socket is dropped mid-flight, upload resumes from acknowledged offset and completes; SHA-256 of stored file matches source; plus 3 parallel uploads through the proxy complete intact.

### Task 8: Real-device verification (Samsung SM-S921B)

- [ ] Start server; open `http://192.168.70.232:8765` in Chrome on the Samsung (via adb + CDP / `am start`), log in with device name + PIN, pick `/sdcard/DCIM/Camera` (2 photos), sync; verify files land in `<dest>/devices/<slug>/files/` with matching hashes; verify re-sync skips both; verify the list in the UI shows them.
- [ ] Samsung resilience check: upload through the drop proxy (port 8766) from the phone, cut the socket mid-upload, confirm resume and final hash match; run 3 parallel uploads.

### Task 9: Cleanup + docs

- [ ] Remove old `server.py` and `index.html` (superseded), keep `PRODUCT.md`, spec, plan, DESIGN.md. Write a short `README.md` (run instructions, flags, transports, device login).
