# Architecture

How the phone page, the desktop app, and the `fileserver` process fit together.

> See also: [HTTP API](http-api.md) · [Development](development.md) · [README](../../README.md)

### Component map

```mermaid
flowchart LR
    subgraph Phone["Phone browser (same Wi-Fi)"]
        UI["assets/index.html<br/>login · upload · library · bin<br/>themes · photo/video/doc viewer"]
    end

    subgraph Desktop["Desktop app — PhotoSync.app"]
        WEB["desktop/index.html<br/>wry + tao webview<br/>(mock IPC in plain Chrome)"]
        DESK["src/bin/deskapp.rs<br/>child process manager<br/>IPC: start/stop, files, bin,<br/>import, cert, QR"]
        WEB <-->|"window.ipc.postMessage<br/>__ipcResult"| DESK
    end

    subgraph Server["fileserver (Rust · Salvo 1.3 · Tokio)"]
        direction TB
        L1["TCP listener :443<br/>HTTP/1.1 + HTTP/2 (TLS)"]
        L2["UDP listener :443<br/>HTTP/3 / QUIC (Quinn)"]
        L3["Loopback HTTP :44790<br/>--local-http (desktop)"]
        R["Router (src/http_api.rs)<br/>REST · gRPC-Web · static · QR"]
        G["gRPC services (src/grpc.rs)<br/>fs.Files: UploadChunk ·<br/>CancelUpload · ListFiles"]
        S["Store (src/store.rs)<br/>accounts · index · sessions<br/>bin · duplicate detection"]
        SR["AI search (src/search/<br/>mod.rs · faces.rs · models.rs ·<br/>embed · rerank · asr · index)<br/>worker thread · face backfill"]
        B["Background tasks<br/>hourly bin purge ·<br/>cert hot-reload (10 s)"]
        L1 --> R
        L2 --> R
        L3 --> R
        R --> G
        R --> S
        R --> SR
        G --> S
        S --> B
        SR -.->|"search/index.jsonl<br/>faces.jsonl · people.json"| Disk
    end

    subgraph Disk["Disk (dest)/"]
        D1["devices.json"]
        D2["devices/&lt;slug&gt;/files/"]
        D3[".bin/ · .tmp/"]
    end

    UI -->|"HTTPS · gRPC-Web over QUIC<br/>fallback HTTP multipart"| L1
    UI -->|"Alt-Svc: h3"| L2
    DESK -->|"curl / loopback"| L3
    DESK -->|"spawns child process"| Server
    S --> D1
    S --> D2
    S --> D3
```

### Request lifecycle

```mermaid
sequenceDiagram
    autonumber
    participant P as Phone browser
    participant L as Salvo listener (TCP h2 / UDP h3)
    participant R as Router + handlers
    participant G as gRPC / REST
    participant S as Store
    participant F as Disk

    P->>L: GET / (HTTPS)
    L->>R: index_handler
    R-->>P: assets/index.html (no-store)
    P->>R: POST /api/login {username, password}
    R->>S: slug_for_device / password check
    S->>F: read devices.json
    S-->>R: slug + folder
    R-->>P: {ok, slug, folder}
    loop per 2 MB chunk (3 parallel workers)
        P->>G: POST /fs.Files/UploadChunk (gRPC-Web frame)
        G->>S: upload_chunk(device, upload_id, offset, final)
        S->>F: append to .tmp/{upload_id}
        S-->>G: {received, done}
        G-->>P: reply frame + grpc-status trailer
    end
    G->>S: record() — hash, dedupe, move file
    S->>F: devices/{slug}/files/{sha12}_{name}
    S->>F: append received.jsonl
    S-->>G: {stored_as, duplicate}
    G-->>P: 200 OK
    P->>R: GET /api/files?all=1
    R->>S: list() + duplicate sightings
    S-->>R: items
    R-->>P: JSON library
```

### Transport ladder

Every upload tries the best transport the client can use and degrades gracefully:

```mermaid
flowchart TD
    A["Client wants to upload"] --> B{"HTTP/3 (QUIC) available?"}
    B -- "yes (browser via Alt-Svc, native fsclient)" --> Q["gRPC-Web / gRPC over QUIC (UDP 443)"]
    B -- "no" --> C{"HTTP/2 / gRPC-Web endpoint reachable?"}
    C -- "yes" --> H["gRPC-Web over TCP (HTTP/1.1 or h2)"]
    C -- "no" --> M["HTTP multipart POST /api/upload"]
    Q --> Z["Store.upload_chunk (same semantics)"]
    H --> Z
    M --> Z
```

- **QUIC (HTTP/3)** — the server advertises `alt-svc: h3=":443"; ma=2592000`; the
  phone's `x-http-version` header (and the badge) reports `QUIC · gRPC-Web`
  once the browser upgrades.
- **gRPC / gRPC-Web** — hand-rolled protocol on Salvo routes: 5-byte frame header,
  `grpc-status` trailers (native h2c) or a trailer frame (gRPC-Web over HTTP/1.1),
  prost messages generated from `proto/fileserver.proto` via `protox` + `prost-build`.
- **HTTP multipart** — streaming parser (`src/multipart.rs`) writes each file part
  to a temp file while hashing SHA-256; final fallback and used by the mobile
  library "Save edited copy" path.
- **Native client** (`fsclient`) negotiates QUIC → h2c → HTTP.

### Resumable upload state machine

Chunks are idempotent and keyed by `upload_id` + `offset`. After a disconnect the
client asks the server for the acknowledged offset and continues from there —
finished uploads are cached so a resent final chunk returns `Finished` instead of
failing.

```mermaid
stateDiagram-v2
    [*] --> Uploading: POST UploadChunk (upload_id, offset=0)
    Uploading --> Appended: bytes accepted
    Uploading --> AlreadyHas: retry of an acknowledged chunk
    Uploading --> OffsetAhead: client ahead of server
    OffsetAhead --> Uploading: client rewinds to received offset
    Appended --> Uploading: next 2 MB chunk
    Uploading --> Finalizing: final=true
    Finalizing --> Finished: file recorded, hash deduped
    Finished --> Finished: retry returns cached result
    Uploading --> Cancelled: CancelUpload(upload_id)
    Cancelled --> [*]
    Finished --> [*]
```

Three parallel workers stream 2 MB chunks with exponential backoff; a dropped
connection or proxy mid-flight resumes rather than restarting from zero.

### Storage layout

```
<dest>/
├── devices.json                      # accounts: name -> {password (sha256 hex), legacy, slug, first_seen}
├── devices/
│   └── <slug>/
│       ├── files/<sha256[:12]>_<name>
│       └── received.jsonl            # append-only FileEntry index (hash, name, category, source,
│                                     #   size, mime, received, stored_as, duplicate_of, duplicate_owner)
├── search/
│   ├── index.jsonl                   # append-only search index (chunks + vectors)
│   ├── faces.jsonl                   # per-hash face boxes + embeddings + explicit tags
│   └── people.json                   # named people and their face references
├── duplicates.json                   # cross-account duplicate sightings
├── .bin/
│   ├── index.json                    # BinRecord[] — deleted_at, expires_at (30 days)
│   └── <id>_<stored_as>              # moved bytes, restorable until expiry
└── .tmp/                             # in-flight chunk uploads (swept on start)
```

- **Duplicate detection** — every recorded upload is keyed by SHA-256 across all
  accounts. A repeat upload stores **no extra bytes**; it is recorded as a
  sighting (`duplicate_of`, `duplicate_owner`) and grouped under **Duplicates**.
- **AI search & faces** — `src/search/` indexes uploads in a background worker
  (text/vision embeddings, transcript, rerank) and detects/labels faces with
  buffalo_l; a backfill scans existing photos for faces on startup. Models are
  downloaded on demand into `<models-dir>` (not bundled).
- **Soft delete / Bin** — `delete_file` moves bytes to `.bin/` and removes the
  index line; items restore for **30 days**, then the hourly task (and startup)
  purges them permanently.

---

