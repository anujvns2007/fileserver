# Built-in AI Search (semantic + speech) — Design

Date: 2026-12-31
Status: Draft for builder check

## Intent

Make the files already synced into Photo Sync findable by meaning and by voice, not
just by filename: type or say "beach at sunset" and find the right photo, the PDF
that discusses it, or the voice note / video where someone talked about it. All
inference runs locally in the existing `fileserver` binary; no cloud, no account,
no big model. The app stays small: models are not bundled in the binary or the
installer — they sit in a models folder that can be downloaded on demand or
supplied from outside.

## Why now

Uploads already land in per-account folders with a stable content hash, filename,
MIME and category (`FileEntry`). There is no search beyond a filename substring
filter in the desktop app. The user asked for embedding-based search over photos,
videos and documents, a small reranker, and TinyASR-based speech search, with
external-model capability.

## Decisions already made with the user

| Decision | Choice |
|---|---|
| Photo/document embedding | EmbeddingGemma-2 (`google/embeddinggemma-2`, Apache-2.0), **text + vision encoders**, q4 ONNX |
| Languages | English-only speech and reranker; documents of any language still embed (Gemma-2 is multilingual) |
| Model delivery | Configurable models folder (default app data), `--models-dir`/Settings override, on-demand download from Settings; app works untouched without models (search degrades to filename match) |
| Search UI | Desktop app **and** phone browser library tab, both with type + voice search |
| Architecture | **A — in-process** search module inside `fileserver` (rejected: B sidecar `fsindex`, C external model server) |

## Goals

1. Every uploaded photo, video, audio file and document is processed by a background
   worker: images are embedded by pixels, documents by extracted text, audio/video
   by TinyASR transcript + extracted audio features; all in one 256-d vector space.
2. `GET /api/search?q=…` returns ranked files with a text snippet and match badges
   (filename / in photo / in document / spoken words).
3. Voice search: browser records a short clip, server transcribes it with TinyASR,
   runs the same search, and returns the transcript with the results.
4. A small cross-encoder reranker (MiniLM-L6, 23 MB) refines the top 30 candidates.
5. Models are a folder, not code: download per model from Settings, or point at an
   outside folder / mirror. Engine and UI stay useful when a model is missing.
6. Works for both desktop operator (all accounts) and phone user (own account).

## Non-goals

- LLM chat / RAG answers over the library, summarization, caption generation.
- OCR of printed text in photos (not chosen); visual video-frame embedding or
  H.264 decoding (audio track only for video; encoded video keywords come from the
  transcript, filename and shooting metadata is not indexed).
- Cloud model calls, remote administration, multi-user authentication.
- Language packs for speech other than English (TinyASR pack `en-es-it-pt` is
  installed for English; the pack mechanism is extensible later).
- HEIC decode (no Rust decoder without libheif): HEIC photos are indexed by
  filename only, marked `skipped`.

## Anti-goals (failure even if it technically works)

- Blocking uploads or the request loop while embedding/transcribing.
- Buffering whole videos or audio files in RAM during indexing.
- A search box that silently returns nothing when a model is missing — it must say
  what is missing and still search filenames.
- Shipping 300+ MB of models inside the binary or the `.dmg`.
- Returning files that are deleted / in the bin as results.

## Constraints

- Rust 2021, toolchain 1.101 already installed; `ort` 2.0.0-rc.15 requires Rust
  1.92 (satisfied). `Cargo.lock` already contains `reqwest 0.13.6` (transitive);
  reuse it for downloads rather than adding a new HTTP client.
- Server is one binary `fileserver`; desktop shell `deskapp` spawns it with
  `--dest`, `--port`, `--cert-dir`, `--local-http 44790` (`src/bin/deskapp.rs:185`).
- Persistence pattern in the repo: append-only JSONL under `<dest>/` replayed at
  startup (`received.jsonl`, bin). Follow it for the index.
- Phone browser is HTTPS + modern Chrome/Safari; microphone needs a secure context
  (already HTTPS). Desktop is a wry/WKWebView on macOS and WebKitGTK on Linux.
- Home-scale corpus: thousands to low tens of thousands of files. In-memory
  brute-force vector search is acceptable at this scale.
- No new UI framework: both UIs are single inline HTML files (`desktop/index.html`,
  `assets/index.html`) in the warm-paper design world (see `DESIGN.md`).

## Model set and sizes

All from Hugging Face, pinned by revision (`?revision=<sha>`) and SHA-256 in
`src/search/models.rs`.

| Model id | Source @ revision | Files | License | Size |
|---|---|---|---|---|
| `embed` | `onnx-community/embeddinggemma-2-ONNX` @ `daa72c51243991dfcaf9f9137d2c573d8f7790c0` | `onnx/model_q4.onnx` + `model_q4.onnx_data` (text, 174.5 MB), `onnx/vision_encoder_q4.onnx` + `vision_encoder_q4.onnx_data` (109.1 MB), `tokenizer.json` (30.7 MB), `config.json`, `tokenizer_config.json`, `preprocessor_config.json`, `processor_config.json` | Apache-2.0 | 317 MB |
| `rerank` | `Xenova/ms-marco-MiniLM-L-6-v2` @ `a09144355adeed5f58c8ed011d209bf8ee5a1fec` | `onnx/model_quantized.onnx` (23.1 MB), `tokenizer.json`, `tokenizer_config.json`, `config.json` | Apache-2.0 (base `cross-encoder/ms-marco-MiniLM-L-6-v2`) | 24 MB |
| `asr` | `TelegramMessenger/TinyASR` @ `0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239` | `models/en-es-it-pt.tzf.gz` (32.2 MB → gunzipped `en-es-it-pt.tzf`), `models/silero_vad.onnx.gz` (1.9 MB → `silero_vad.onnx`) | GPL-3.0-or-later (tinyasr 0.1.0 crate + model files; Silero VAD MIT) | 34 MB |
| `faces` | `immich-app/buffalo_l` @ `d09715916a0778919a770c343533641e250b8699` | `detection/model.onnx` (16.9 MB → `det.onnx`), `recognition/model.onnx` (174.4 MB → `rec.onnx`) | InsightFace non-commercial research license | 191 MB |

(`embed-gguf` — the llama.cpp GGUF embedder — is the default text/vision embedder when a GGUF is configured; see README.)

File SHA-256 values (LFS oid) for the manifest:
`model_q4.onnx` `f9eeba97…a477a9`, `model_q4.onnx_data` `c3975f2d…3df49`,
`vision_encoder_q4.onnx` `7ea28422…61d96`, `vision_encoder_q4.onnx_data` `0a9d6c92…f704c`,
`tokenizer.json` (embed) `4d777ef5…28be4`, `config.json` (embed) `8d011bfe…90d1d`,
`tokenizer_config.json` (embed) `17bd5d6e…04874`, `preprocessor_config.json`
`9344893f…c21daa`, `processor_config.json` `168f6a08…f69c`,
`model_quantized.onnx` `e9d8ebf8…fbe`, `tokenizer.json` (rerank) `d241a60d…9e5c66`,
`tokenizer_config.json` (rerank) `0b29c7bf…29f53`, `config.json` (rerank)
`d827779a…d37e`, `en-es-it-pt.tzf.gz` `7f2dcfcf…e20`, `silero_vad.onnx.gz`
`4f4fd094…bc13` — full hashes are in the plan.

Total download ≈ 375 MB (English). Embedding dimension: **256** (Gemma-2 MRL
truncation, L2-renormalized after truncation; quality is near-lossless at 256 per
the model card). Query/document prefixes per the model card:
`task: search result | query: {q}` and `title: {filename} | text: {content}`
(images go without a prefix).

Runtime crates: `ort` 2.0.0-rc.15 (ONNX Runtime, `download-binaries` default
feature), `tokenizers` 1.x (HF tokenizer JSON), `tinyasr` 0.1.0 (pure Rust ASR,
takes the `.tzf` bytes and VAD ONNX bytes), `image` 0.25 (JPEG/PNG/WebP/GIF/BMP/TIFF),
`pdf-extract` (PDF text), `symphonia` 0.6 with `mp3, aac, isomp4, ogg, vorbis,
opus, wav, flac, aiff` features (audio decode for uploaded media; not needed for
voice queries), `flate2` (gunzip TinyASR files), `zip` (DOCX/ODT container),
`reqwest` (already in lock) for downloads.

## Approaches considered

1. **A. In-process engine inside `fileserver` (chosen).** One binary, one process,
   shared `Store` and router; background worker thread does CPU work off the
   request path; index lives beside the files. Cost: binary grows by ONNX Runtime
   (~20–30 MB static) and CPU work shares the machine with transfers.
2. B. Sidecar `fsindex` binary. Leaner server binary, index upgradeable alone.
   Rejected: second process to supervise from both `fileserver` and `deskapp`,
   two artifacts to ship, IPC failure modes.
3. C. External model server (Ollama/llama.cpp/HTTP). Smallest binary. Rejected:
   nothing works out of the box; stops being "built-in"; phone flow depends on a
   half-configured external service.

## Design

### 1. Module layout (`src/search/`)

| File | Responsibility |
|---|---|
| `mod.rs` | `SearchEngine` facade: config, status, `enqueue`, `search`, `voice_search`; owns worker thread + queue |
| `models.rs` | Model manifest (ids, pinned HF URLs + revisions + sha256, sizes, target file names), `models_dir` layout, source-override file, downloader with progress + atomic rename |
| `index.rs` | Append-only `<dest>/search/index.jsonl`, in-memory index, persistence/replay, chunk vectors |
| `extract.rs` | Per-file content extraction: image file, text-like docs, PDF, DOCX, audio/video → `Extracted { chunks: Vec<TextChunk>, image: Option<PathBuf> }` |
| `embed.rs` | EmbeddingGemma-2 text encoder, vision encoder wrapper; tokenization; 256-d truncate + normalize; query/document prefixes |
| `rerank.rs` | MiniLM cross-encoder scoring of (query, passage) pairs |
| `asr.rs` | TinyASR wrapper: transcribe waveform → segments `{text, start, end}`; voice clip decode (WAV) |
| `audio.rs` | Symphonia decode of uploaded media to 16 kHz mono f32 stream; duration/chunking |
| `rank.rs` | Hybrid fusion: lexical score + cosine, dedupe by file, top-K, optional rerank |
| `embed_llama.rs` | llama.cpp GGUF text+vision embedder (default text embedder when a GGUF is configured) |
| `settings.rs` | Per-model source overrides: existing folder, HF repo URL, external endpoint config, `sources.json` |
| `external.rs` | OpenAI-compatible external inference client for embed/rerank/asr |
| `faces.rs` | buffalo_l SCRFD detection + ArcFace 512-d embeddings, `FaceStore` (`faces.jsonl`/`people.json`), tagging/matching — see [face tagging design](2026-12-31-face-tagging-design.md) |

`AppState` (`src/http_api.rs`) gains `search: Option<Arc<SearchEngine>>`. `main`
constructs it unless `--no-search`; `router` handlers reach it via the existing
`state(depot)` helper. `Store::record` and the multipart/gRPC/import/save paths all
converge on `Store::record` returning `RecordResult { duplicate, stored_as, hash }`;
after a non-duplicate record (and after bin restore), the caller notifies
`engine.enqueue(Notify { hash, slug, stored_as })` — one helper
`notify_indexed(&AppState, &RecordResult, slug)` used at the three call sites
(gRPC upload, `/api/upload`, `/api/admin/import` + `/api/admin/save`).

### 2. Models folder and delivery

```
<models-dir>/                      # default: macOS ~/Library/Application Support/PhotoSync/models,
                                   #          Linux ~/.local/share/PhotoSync/models
  embeddinggemma-2/                # files listed in manifest
  rerank-minilm-l6/
  tinyasr/
  sources.json                     # optional: {"hf_base_url": "https://mirror.internal/hf"} 
```

- `--models-dir PATH` on `fileserver`; Settings → Search & AI → "Models folder"
  shows it and "Change…" writes the path into desktop `config.json` (existing
  `config_path()` in `deskapp.rs`) and restarts the server with `--models-dir`.
  Pointing at an external folder (shared drive, USB, another machine's copy) is
  the "models from outside" capability; a `sources.json` in that folder redirects
  downloads to an internal Hugging Face mirror.
- Default models dir is resolved in `deskapp` and passed explicitly; when
  `fileserver` runs standalone without the flag, default to platform app-data as
  above (via `HOME`/`XDG_DATA_HOME`).
- Download (`POST /api/search/models/{id}/download`, loopback-only): streams each
  file to `<models-dir>/<model>/<name>.part`, verifies sha256, renames; progress is
  polled from `GET /api/search/models`. Gunzip for `.gz` files after verify.
  Failure leaves existing files untouched; re-download overwrites.
  URL = `{hf_base_url}/{repo}/resolve/{revision}/{file}` where `hf_base_url`
  defaults to `https://huggingface.co` and may be overridden in `sources.json`
  (a mirror serving the standard HF repo layout); the pinned revision stays in
  the manifest.
- Remove (`DELETE /api/search/models/{id}`, loopback-only): only offered when
  the models folder is the app's default folder (`owned: true` in the manifest
  response). In an outside/external folder the UI hides Remove and shows the path
  instead (never delete files in a shared folder). Removing deletes the model's
  files on disk, unloads it from memory if loaded (next search falls back to
  degraded mode), and marks its records `unavailable_model` for re-index when it
  is installed again.
- A model is `ready` when every manifest file exists with matching size (sha256
  checked at download and once at load). Mismatch → state `invalid` with reason;
  search still works in degraded mode.
- No models installed at all: search returns filename substring matches and
  `mode: "filename"`, with `models_missing: ["embed", …]` in the response so the
  UI can show a calm banner: "Search is limited to file names. Install models in
  Settings → Search & AI." (phone: "Ask the computer to install AI models.").
- Loading is lazy per model on first use and kept in memory for the server's
  lifetime; `embed` loads only when a file needs embedding/search needs a query
  vector; `asr` loads on first transcription/voice query; `rerank` on first rerank.

### 3. What gets extracted and indexed

Index unit = **one record per unique content hash** (`<dest>/search/index.jsonl`),
because dedupe means the same bytes can be referenced from multiple accounts.

Record:
```json
{"v":1,"hash":"…","model":"embeddinggemma-2-q4","dim":256,"status":"indexed",
 "source":"vision|text|transcript|filename","title":"IMG_1234.jpg",
 "chunks":[{"kind":"image|text|spoken","text":"…","ts":[12.0,18.4],
            "vec":"<base64 f32 LE × 256>"}]}
```
`status`: `indexed` | `skipped` (with `reason`, e.g. `heic_unsupported`,
`no_audio_track`, `decode_failed`, `too_large`) | `unavailable_model` (retried
when the model becomes ready). A record with zero chunks still stores
`title`/`filename` for lexical hits.

Two stages so partial work is kept: the worker first writes a `chunks` record
with `vec` omitted per chunk (`vectors: false`) when `embed` is not ready, and a
later pass embeds those chunks from their stored text without re-running
extraction (no second TinyASR pass on long video). If `asr` is missing for an
audio/video file the record is `unavailable_model` and only that file is
re-extracted when `asr` becomes ready. `vectors: true` + `model` id marks a
fully embedded record; a model change (`model` id differs) re-embeds from stored
chunks, re-extracting only if chunk text is missing.

Extraction by `FileEntry.category` / MIME / extension:

| Input | Extraction | Chunks |
|---|---|---|
| Image (jpeg/png/webp/gif/bmp/tiff) | one image chunk: filename/title + vision encoder output of the downscaled image (preprocess per `processor_config.json`: rescale 1/255, patch 16, pooling 3, max_soft_tokens 280; implementation mirrors Gemma4ImageProcessor). Filename also in the chunk text for lexical match | 1 vector (`kind: "image"`, text = filename) |
| Text-like docs (`.txt .md .markdown .json .csv .tsv .xml .html .htm .log .yaml .yml .toml .ini`, source code extensions) | read as UTF-8 lossy, strip HTML tags for html, cap 1 MB read | split ~800 chars on paragraph/line boundaries, ≤ 64 chunks, each `title: name | text: chunk` |
| PDF | `pdf-extract` text; encrypted/scanned → `status: skipped, reason: no_text` (still filename-searchable) | same splitting, ≤ 64 chunks |
| DOCX / ODT | read `word/document.xml` / `content.xml` with the `zip` crate (0.2/2.x, deflate feature), strip tags | same |
| Audio (mp3/m4a/aac/wav/flac/ogg/opus/aiff) | Symphonia → 16 kHz mono, TinyASR full-context transcription with timestamps | transcript segments grouped to ~800 chars with `[start,end]`; each embedded as text; plus excerpt in `snippet` |
| Video (mp4/m4v/mov/webm/mkv) | audio track with Symphonia → TinyASR transcript (same as audio; no audio track → `skipped, no_audio_track`) plus one representative frame → vision chunk (`frame`, `in video`) and video-frame faces | audio as speech + frame as vision; also the source of `/api/thumb` for videos |
| Anything else | filename only | lexical only |

Symphonia HE-AAC is unsupported (known); such files are `skipped,
decode_failed`. Video audio decoded in a streaming loop with a cap on decoded
duration per job (default 4 h) and memory (segments processed in 60 s windows by
TinyASR's `Transcription` iterator, never whole-file PCM in RAM).

Pre-existing files: on startup the engine walks every account's `Store::list`
and enqueues any hash with no record (or a record whose `model` != current model
id, once the embed model is ready). A "Rebuild index" (loopback) truncates
`index.jsonl` and re-enqueues everything. Deleting a file only removes its bin
copy; the hash record stays (dedupe-friendly); bin/removed files are filtered out
of results by joining against currently visible `Store::list` entries.

### 4. Worker

- One dedicated `std::thread` worker (not a tokio task) pulling from a
  `std::sync::mpsc` queue; `ort`/tokenizers/tinyasr are blocking CPU work.
  Uploads never wait on it; `enqueue` is non-blocking (`try_send`, dedupe by hash
  with an in-flight set).
- Concurrency: 1 job at a time (avoids CPU thrash during transfers); ONNX Runtime
  intra-op threads capped (default `min(4, cores-1)`), TinyASR `set_threads`
  likewise. Images/PDFs are read one at a time; audio/video PCM streamed in
  windows.
- Per-job size/time guards: images > 40 MB skipped; documents first 1 MB text;
  audio/video > 4 h skipped (`too_large`); no unbounded allocations.
- Index append under the existing `Mutex` pattern (`Store` style); on startup the
  engine replays `index.jsonl` into memory (last record per hash wins, tombstones
  ignored).

### 5. Search pipeline

`search(query, filter, limit)`:
1. If `embed` is ready: embed query with prefix → 256-d normalized vector.
2. Vector scan over all in-memory chunk vectors (≤100k chunks target) → cosine
   per chunk, best chunk per hash.
3. Lexical: lowercase query terms split on whitespace, match against filename
   and chunk text (substring per term; filename match weight 1.0, text match 0.5),
   normalized by term count → `lex` in [0,1].
4. Fuse: `score = 0.65 * cos + 0.35 * lex`; when no vectors (`embed` missing)
   score = `lex` only and `mode = "filename"` (if `q` is one literal substring)
   or `"lexical"` (term match). Keep top 30 distinct hashes that are visible to
   the filter (`device` slug or all accounts; `kind` from `category`/mime; files
   in the bin excluded).
5. Rerank (if `rerank` ready and ≥1 candidate): cross-encoder on
   `(query, passage)` where passage = best chunk text (prefixed by filename when
   the chunk has no filename), first 512 tokens; order by rerank score desc.
   `mode = "hybrid"`. If rerank fails, keep fused order.
6. Build results: `{name, stored_as, device (slug), category, mime, size,
   received, score, snippet (≤160 chars around the match), chunk_ts (for spoken
   hits), badges: ["in photo" | "in document" | "spoken words", "file name"]}`.
   Cap `limit` 1..=50 (default 30).

Voice query (`POST /api/search/voice`): body is `audio/wav` (16 kHz mono 16-bit
PCM produced in the browser from `getUserMedia` via AudioContext + a small JS WAV
encoder — no codec dependency server-side), ≤ 30 s (≤ ~1 MB, reject 413 beyond
2 MB). Server decodes WAV, runs TinyASR full-context (VAD inside TinyASR),
takes the transcript text, calls the same search pipeline with the caller's
filter (`?device=` / `?all=1`, `&kind=`), returns
`{ok, transcript, results, mode}`. Empty transcript → 200 with `transcript: ""`
and a friendly `error: "nothing heard"`-style message field? No — return
`{ok:true, transcript:"", results:[]}` and let the UI say "Didn't catch that —
try again."; `asr` missing → 503 `{ok:false, error:"speech model not installed"}`.

Endpoints (all JSON envelope `{ok,…}` like existing handlers):

| Method | Path | Guard | Purpose |
|---|---|---|---|
| GET | `/api/search?q=&device=&all=1&kind=&limit=` | same as `/api/files` (device or `all=1`) | semantic + lexical search |
| POST | `/api/search/voice?device=&all=1&kind=` | same | WAV body → transcript + results |
| GET | `/api/search/status` | public (same as `/api/health`) | `{ready, models:{embed,rerank,asr,faces: ready/downloading/missing/invalid}, indexed, pending, skipped, failed, queue, dim}` — no host paths on the public endpoint |
| GET | `/api/search/models` | loopback-only | manifest list + installed state + download progress + `models_dir`, `owned` |
| POST | `/api/search/models/{id}/download` | loopback-only | start download |
| DELETE | `/api/search/models/{id}` | loopback-only | remove (default folder only, see §2) |
| POST | `/api/search/reindex` | loopback-only | truncate index, re-enqueue all |
| GET | `/api/faces?hash=` | auth | faces of a photo: bbox, label, recognized, tagged |
| POST | `/api/faces/tag` | auth | `{hash, index, name}` tag/clear a face (embedding joins the person's references) |
| GET | `/api/faces/crop?hash=&index=` | auth | 160 px JPEG face thumbnail |
| GET | `/api/faces/people` | auth | named people with refs/tagged/recognized counts |
| DELETE | `/api/faces/people/{id}` | auth | remove a person and clear its tags |

`kind` takes the existing UI keys `all|photos|videos|documents|audio` (audio
files get their own `audio` key; `documents` keeps today's behaviour and includes
audio except when `audio` is requested; an unknown or empty `kind` = `all`).
Both `kind` and `device` accept comma-separated multi-select lists
(`kind=photos,documents`, `device=anuj,priya`); a file matches when any listed
value matches. The phone and desktop Files tabs expose these as multi-select
dropdowns (All types / Photos / Videos / Documents and All users / each user). The
filter is applied at the result-join step from `FileEntry.category`/MIME, not at
chunk level.

`all=1` in existing `/api/files` is actually not loopback-guarded today (README
says loopback for admin only). Keep `/api/search?all=1` consistent with
`/api/files?all=1` (phone UI uses it for "All users" filter already). Model
management and reindex are loopback-only (`is_loopback`).

### 6. CLI flags

- `--models-dir PATH` — models folder (overrides platform default).
- `--no-search` — disable engine (tests, CI, low-power hosts): handlers return
  filename matches only with `models_missing` note.

### 7. Desktop UI (`desktop/index.html`, `src/bin/deskapp.rs`)

- Files view: the existing search input becomes semantic search. Typing ≥2 chars
  (300 ms debounce) calls `GET {localUrl}/api/search?q=…&all=1&kind=…`;
  clearing restores the normal list. Result rows: existing table columns,
  a snippet line under the name, a small badge (`Photo`, `Document`, `Spoken`),
  click opens the existing viewer. Enter in an empty box while models are missing
  falls back to the old substring filter.
- Mic button next to the search box: click to start, click to stop (stop also
  after 30 s), shows "Listening…" and a live timer, then posts the WAV to
  `/api/search/voice`, fills the box with the transcript and shows results.
  Desktop webview microphone: Info.plist gets `NSMicrophoneUsageDescription`
  (`scripts/build-dmg.sh`) and `wry` on macOS needs the microphone entitlement for
  WKWebView (`com.apple.security.device.audio-input` when sandboxed; not sandboxed
  here). If `getUserMedia` is unavailable or denied, the mic button shows a
  tooltip "Microphone unavailable" and the rest of search works. **Risk noted**:
  WKWebView mic capture in wry needs verification on macOS; the phone browser
  path is the primary voice surface and is not affected.
- Settings → new "Search & AI" card: three model rows (name, size, state, action
  Download / Remove, progress bar) served from `GET /api/search/models` through
  the deskapp IPC (`curl`, same pattern as other commands); models folder path +
  Change… button (folder picker → save to config → restart server); index status
  line ("1,204 files indexed · 3 pending · 2 skipped") and a Rebuild index button.
- IPC additions in `deskapp.rs`: `search_models`, `search_model_download`,
  `search_reindex`, `choose_models_folder` (extends the existing `handle_ipc`
  match); `status` includes `models_dir` by passing `--models-dir` at start.
- Warm-paper tokens from `DESIGN.md`; no new visual world.

### 8. Phone UI (`assets/index.html`)

- Files tab: a search row above the list (input + mic button). Same API calls with
  the logged-in `device`; results replace the list until cleared (× button).
  Snippet + badge line; tapping opens the existing viewer.
- Mic: same WebAudio → WAV capture (works on iOS Safari and Android Chrome over
  HTTPS; needs a user gesture — the button press). Models-missing state: a line
  "Search limited to file names — ask the owner to install AI models."
- Auth headers: reuse `X-Device` the way `/api/files` does.

### 9. Persistence and cleanup

- `<dest>/search/index.jsonl` (append-only; survives restarts).
- `<dest>/search/` is created lazily on first index write; deleting it triggers a
  rebuild.
- Bin: entries in bin are excluded from results (visible-file join). Purge has
  nothing to do in the index (hash records are tiny).
- The index record survives file deletion so a restore/duplicate keeps its
  embedding.

## Known limits / risks (explicit)

- **ONNX vision input wiring**: the exact input tensors of
  `vision_encoder_q4.onnx` + `model_q4.onnx` (image token ids, pixel_values,
  position ids) must be confirmed from the graphs; plan starts with a probe task
  that prints input/output names and validates a known image/query match.
- **Binary size**: `ort` statically links ONNX Runtime (~20–30 MB per target).
  If size matters, switch to `ort` `load-dynamic` later (not now).
- **First-embed latency**: q4 text encoder on CPU is tens to a few hundred ms per
  chunk; the worker is sequential, so a large first backfill takes minutes (status
  shows progress).
- **Video search**: one representative frame per video (10% in, ≤1.5 s; macOS
  AVFoundation or `ffmpeg`) is embedded with the vision model as a `frame`
  chunk (`in video` badge) and used for the video thumbnail and face detection;
  full per-scene video search is not done.
- **HEIC** photos: filename-only (skipped) — note in UI status ("2 skipped").
- **Desktop microphone in WKWebView** is unverified; phone voice is primary.
- **Brute-force vector scan** in RAM is fine to ~100k chunks (shortcut comment in
  code); revisit with an ANN index beyond that.
- Model licenses: EmbeddingGemma-2 and MiniLM are Apache-2.0 (redistribution allowed with attribution notices in the model folder); TinyASR is
  GPL-3.0-or-later (the `tinyasr 0.1.0` crate and its model files — a GitHub later relicensed to Apache-2.0, crates.io 0.1.0 is GPL). Because the crate
  is statically linked into `fileserver`, shipping binaries that include it carries the GPL distribution obligation; the Settings row shows the real license.
  Document the source/license in Settings model rows.

### 10a. Location (geo) metadata

Photos and videos are scanned for coordinates: JPEG/TIFF EXIF GPS, XMP
`exif:GPSLatitude/GPSLongitude`, and QuickTime ISO 6709 atoms (`©xyz`,
`com.apple.quicktime.location.ISO6709`, `GPSCoordinates`) — Samsung Motion
Photos keep GPS in the MP4 embedded inside the JPEG's `©xyz` atom while zeroing
the JPEG EXIF GPS, so the whole file is scanned for those markers. Coordinates
are reverse-geocoded **offline** from a bundled gazetteer (`assets/geo/`:
GeoNames cities ≥ 15k CC BY 4.0 + Natural Earth 110m country borders): nearest
city within 100 km, else the containing country, else none. Results go to
`<dest>/search/geo.jsonl` (last-wins per hash; `place: null` caches "no geo" so
it is not rescanned).

When the place is known, the image chunk text gets `— City, Country (lat, lon)`
and a `place` chunk `Photo taken in City, Country (lat, lon)` is embedded as
text, so semantic search ("photos taken in Georgia") finds the photos; search
results carry a `place: <label>` badge and `/api/search?place=<key>` filters
exactly. Reel tags gain the place key/country/city so reels get place themes;
daily themes ignore place tokens because places get their own rolling
"Georgia memories" reels (id `place-<key>`, ≥ 4 items, refreshed daily).
`GET /api/geo?hash=`, `/api/geo/places`, `/api/geo/near` expose the data.

### 10. Face tagging & recognition

Photos get an extra pass with buffalo_l: SCRFD detects faces (score ≥ 0.5,
NMS 0.4) and ArcFace produces 512-d normalized embeddings per face, persisted
per hash in `<dest>/search/faces.jsonl`. Named people live in
`<dest>/search/people.json`; tagging a face appends its embedding to the
person's references, and every face is labelled by the best cosine match above
0.40 unless it carries an explicit tag (tags win). The worker indexes faces
for images as they are processed and a startup/after-model-change backfill
scans all visible images missing a buffalo-l record. Search prepends
person-name hits (`face match` / `tagged face` badges) and adds a
`faces: Name1, Name2` badge to other labelled photos; both viewers show face
boxes and crop chips with a name field. Full design, storage and UI details:
[face tagging design](2026-12-31-face-tagging-design.md).

## Verification

- Unit: text chunking; extraction per type with tiny fixtures (txt, html, docx,
  pdf, wav); index append/replay; fusion scoring & dedupe; WAV voice decode.
- Integration (`tests/search_api.rs`, `--no-search`-free but models gated): with
  fixtures in `tests/fixtures/search/` and a tiny fake-embedding hook? No —
  model-dependent tests are marked `#[ignore]` and run manually after model
  download; protocol tests use the degraded (no-model) mode and assert filename
  search + `models_missing`.
- End-to-end on this Mac after downloading models: upload a photo, a PDF and a
  short WAV/MP4; wait for status `indexed`; `curl /api/search?q=…` finds each by
  meaning; `curl --data-binary @voice.wav /api/search/voice` returns the
  transcript and results; desktop and phone screenshots.

## Open items (builder may settle)

- Exact pinned HF revision hashes (fetch at implementation time and record in
  `models.rs`); the sha256 values gathered during design are in the plan.
- Exact preprocess resize math for the vision encoder (spike).
- Whether to cap `all=1` on `/api/search` to loopback like admin routes (follow
  `/api/files?all=1` behaviour; decided: keep consistent with `/api/files`).
