# fileserver — LAN photo & document sync

Sync photos, screenshots, downloads, and documents from a phone browser to a
computer on the same Wi-Fi — one Rust binary, per-device folders, resumable
parallel uploads, and a transport ladder (QUIC → gRPC → HTTP).

## Run

```bash
cargo build --release
./target/release/fileserver --cert-dir certs   # HTTPS + HTTP/3, port 443 (short URL)
./target/release/fileserver --port 8765 --cert-dir certs
./target/release/fileserver --http             # plain HTTP fallback, port 8765
```

Open the printed HTTPS URL (e.g. `https://192-168-70-232.my.local-ip.co` —
port 443 is the default, so no `:port` suffix) on the phone, create an account
(or log in), pick a source, and press **Start sync**. No certificate install is needed on the phone: the `*.my.local-ip.co`
wildcard certificate from local-ip.co is signed by a public CA (GlobalSign) that
browsers already trust, and the name resolves to your LAN IP via DNS.

With HTTPS the browser is a secure context, so Chrome uses **HTTP/3 (QUIC)** for
the gRPC-Web uploads (via the server's `alt-svc: h3` header) and folder picking
(`showDirectoryPicker`) works too. Plain `--http` keeps the old HTTP/1.1 +
gRPC-Web + HTTP multipart path and generates a self-signed cert for QUIC.

Flags: `--cert-dir DIR` (server.pem / server.key / chain.pem), `--tls-cert`,
`--tls-key`, `--tls-chain`, `--no-quic`, `--http`.

### Certificate renewal

The local-ip.co wildcard cert is valid ~6 months. Rotate it in place:

```bash
./scripts/renew-cert.sh certs        # downloads from local-ip.co, validates, replaces
```

A server started with `--cert-dir` watches the files and hot-reloads the TLS
config within ~10 seconds — no restart, no phone changes (the domain
`<ip-dashes>.my.local-ip.co` follows your LAN IP and the wildcard covers every
IP). Schedule it monthly with cron, e.g.:

```
0 4 1 * * /path/to/fileserver/scripts/renew-cert.sh /path/to/fileserver/certs >> /tmp/fileserver-cert.log 2>&1
```

The same cert can be copied to other computers running the server — only the
URL changes (`https://<that-ip-dashed>.my.local-ip.co:8765`).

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

## Desktop app (macOS .dmg / Linux AppImage)

Single-click operator shell (`src/bin/deskapp.rs`, wry + tao) with a dashboard
UI (`desktop/index.html`): start/stop the server, pick the storage folder, copy
the phone URL, browse received files with thumbnails, delete files, and see the
**Duplicates** report (same photo/video uploaded from another account or device).

```bash
scripts/build-dmg.sh        # macOS -> dist/PhotoSync.dmg
scripts/build-appimage.sh   # Linux (needs appimagetool) -> dist/PhotoSync-<arch>.AppImage
```

Duplicate detection: every upload is keyed by SHA-256; a repeat upload (same
account or another account) stores no extra bytes and is recorded as a sighting.
API: `GET /api/duplicates`, `GET /api/admin/files`, `DELETE /api/files/{stored}`
(localhost-only), `GET /api/accounts` (localhost-only).

## Bin (30-day retention)

Deleting a file moves it to the bin (`<dest>/.bin/`) instead of erasing it;
items stay restorable for **30 days**, after which a background sweep (hourly)
and startup purge removes them permanently. APIs: `GET /api/bin`,
`POST /api/bin/{id}/restore`, `DELETE /api/bin/{id}`,
`GET /api/bin/{id}/preview`. Available from the phone page's **Bin** tab and the
desktop app's **Bin** view (Restore / Delete permanently, days-left counter).
