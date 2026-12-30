# fileserver — LAN photo & document sync

Sync photos, screenshots, downloads, and documents from a phone browser to a
computer on the same Wi-Fi — one Rust binary, per-device folders, resumable
parallel uploads, and a transport ladder (QUIC → gRPC → HTTP).

## Run

```bash
cargo build --release
./target/release/fileserver                 # port 8765, dest ./uploads
./target/release/fileserver --port 9000 --dest ~/inbox
```

Open the printed LAN URL (e.g. `http://192.168.70.232:8765`) on the phone,
create an account (or log in), pick a source, and press **Start sync**.

On the first run the server generates a self-signed cert under `<dest>/certs/`
for the QUIC/HTTP3 listener; no trust setup is needed.

## What happens

- **Register / login** (`POST /api/register`, `POST /api/login`): username +
  password. Each account owns one folder `<dest>/devices/<slug>/files/`, kept
  across devices and sessions (log in from any phone and files go to the same
  place). Passwords are stored as SHA-256 hex in `devices.json`. No real auth —
  this just names and separates folders. Legacy device-name/PIN records migrate
  automatically (the PIN becomes the password).
- **Scan**: Android Chrome can pick a folder and walk subfolders; other browsers
  fall back to the system file picker. Files are filtered by source and by the
  type filter row (All / Photos / Videos / Documents / PDFs).
- **Upload**: 2 MB chunks via gRPC-Web (`fs.Files/UploadChunk`), 3 parallel
  workers, retry with backoff, resume from the server's acknowledged offset after
  a dropped connection; plain HTTP multipart `POST /api/upload` as final fallback.
- **Dedupe**: SHA-256 content addressing per device; resending a file is skipped.
- **List / download**: `GET /api/files`, `GET /api/download/<stored_as>` with the
  `X-Device` header.

## Transports

| Layer | Port | Who uses it |
|---|---|---|
| HTTP/1.1 + h2c (cleartext HTTP/2) | TCP 8765 | Web UI, REST, gRPC-Web, native gRPC |
| HTTP/3 (QUIC, self-signed TLS) | UDP 8765 | native `fsclient` (negotiated first) |
| gRPC / gRPC-Web (`UploadChunk`, `CancelUpload`, `ListFiles`) | TCP/UDP 8765 | browser + native client |
| HTTP multipart `/api/upload` | TCP 8765 | last-resort fallback |

Browsers cannot open raw QUIC/UDP or h2c without a trusted TLS cert, so the
browser page uses gRPC-Web over HTTP/1.1 and falls back to HTTP multipart if the
RPC endpoint is unavailable.

### Native CLI

```bash
cargo build --bin fsclient
./target/debug/fsclient --host 192.168.70.232 --port 8765 \
    --user rahul --password secret upload ./photo.jpg --category camera --source DCIM
./target/debug/fsclient --host ... --user rahul --password secret register   # create account
./target/debug/fsclient ... --transport auto|quic|grpc|http list
```

`auto` negotiates QUIC (HTTP/3) → gRPC (h2c) → HTTP and prints the chosen one.

## Storage layout

```
<dest>/
  certs/cert.pem, key.pem
  devices.json                     # name -> {pin, slug, first_seen}
  devices/<slug>/
    files/<sha256[:12]>_<name>
    received.jsonl                 # append-only index
  .tmp/                            # in-flight upload chunks (swept on start)
```

## Tests

```bash
cargo test -- --test-threads=1
```

Unit tests cover slug/filename sanitisation, PIN/collision rules, dedupe, and
chunked resume semantics. Integration tests start a real server and exercise:
QUIC health, gRPC-Web chunked + resumed uploads, native h2c and QUIC gRPC,
multipart + device isolation, and parallel uploads through a proxy that drops
connections mid-flight.

## Docs

- Design spec: `docs/superpowers/specs/2026-12-30-rust-fileserver-design.md`
- Implementation plan: `docs/superpowers/plans/2026-12-30-rust-fileserver-plan.md`
- Product truth: `PRODUCT.md`
- UI direction / design system: `DESIGN.md`
