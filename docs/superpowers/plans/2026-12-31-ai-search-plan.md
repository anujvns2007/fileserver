# Built-in AI Search Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add local semantic + speech search over synced photos, videos and documents inside `fileserver`, using EmbeddingGemma-2 (text + vision), a MiniLM reranker and TinyASR, with models living in a configurable/downloadable folder.

**Architecture:** In-process `src/search/` module inside `fileserver`: a background worker embeds/transcribes each recorded file into an append-only `<dest>/search/index.jsonl` (256-d vectors); `GET /api/search` fuses lexical + cosine and reranks the top 30 with MiniLM; `POST /api/search/voice` transcribes a WAV clip with TinyASR and runs the same search. UI in desktop Files and phone Files tab has a search box + mic; Settings gains a Search & AI card for model downloads and the models folder.

**Tech Stack:** Rust 2021, `ort` 2.0.0-rc.15 (ONNX Runtime), `tokenizers` 1.x, `tinyasr` 0.1.0, `image` 0.25, `pdf-extract` 0.12, `zip`, `flate2`, `symphonia` 0.6 (mp3/aac/isomp4/ogg/vorbis/opus/wav/flac/aiff), `reqwest` (already in lock), `base64` (already a dep).

**Spec:** `docs/superpowers/specs/2026-12-31-ai-search-design.md`

## Global Constraints

- One binary `fileserver`; desktop `deskapp` spawns it (`--dest`, `--port`, `--cert-dir`, `--local-http 44790`).
- Models are never bundled; app works degraded (filename search) when models are missing.
- No upload/request-loop blocking: all inference on a dedicated worker thread; audio/video streamed in windows, never whole-file PCM in RAM.
- Admin/model routes are loopback-only via existing `is_loopback(req)` (`src/http_api.rs:554`).
- JSON envelopes `{ok: true, ...}` / `{ok: false, error: "..."}` via `json_resp`.
- Persistence: append-only JSONL under `<dest>/`, replayed at startup (like `received.jsonl`).
- Models: EmbeddingGemma-2 q4 (317 MB, dim 256), MiniLM-L6 reranker (24 MB), TinyASR `en-es-it-pt` + Silero VAD (34 MB). Licenses Apache-2.0.
- Do not add `Co-Authored-By` trailers to commits; commit with the global gitconfig identity.

## Review Focus

- Model missing / partially installed: search must return filename matches with `models_missing`, never an error page.
- Voice clip empty, silent, >30 s, or not WAV: return `{ok:true, transcript:"", results:[]}` for silence; 413 for >2 MB; 400 for non-WAV.
- A file uploaded, deleted to bin, then searched: never returned; restored from bin: searchable again.
- Path traversal in model file names / uploads: model manifest file names are fixed strings, never from request input.
- Unicode/odd filenames and empty extracted text (scanned PDF, HEIC, video without audio): record `skipped` with a reason, still filename-searchable.

---

## File Structure

- `Cargo.toml` — add search crates.
- `src/lib.rs` — `pub mod search;`
- `src/search/mod.rs` — `SearchEngine` facade, config, worker thread, queue, status, backfill.
- `src/search/models.rs` — manifest, models dir, `sources.json`, downloader, ready/remove/owned.
- `src/search/index.rs` — JSONL records, replay, in-memory chunk vectors.
- `src/search/extract.rs` — text/PDF/DOCX/ODT extraction + chunking.
- `src/search/audio.rs` — Symphonia decode to 16 kHz mono windows; WAV parse.
- `src/search/asr.rs` — TinyASR wrapper.
- `src/search/embed.rs` — Gemma-2 text + vision encoders, prefixes, 256-d normalize.
- `src/search/rerank.rs` — MiniLM cross-encoder.
- `src/search/rank.rs` — fusion, filters, dedupe, top-K.
- `src/http_api.rs` — `AppState.search`, routes, notify on record.
- `src/main.rs` — `--models-dir`, `--no-search`, construct engine.
- `src/bin/deskapp.rs`, `scripts/build-dmg.sh` — models dir flag, IPC for models, mic plist key.
- `desktop/index.html` — search results, mic button, Settings Search & AI card.
- `assets/index.html` — search row + mic on Files tab.
- `tests/search_api.rs` — degraded-mode API tests.
- `tests/fixtures/search/` — tiny txt/html/pdf/docx/wav fixtures.

## Shared types (defined in Task 1, used throughout)

```rust
// src/search/mod.rs
pub struct SearchConfig { pub dest: PathBuf, pub models_dir: PathBuf, pub owned_models_dir: bool }
pub struct SearchEngine { /* config, models, index, queue, status */ }
pub enum Fail { MissingModel(&'static str), Io(std::io::Error), Decode(String), TooLarge }
pub struct Chunk { pub kind: String, pub text: String, pub ts: Option<[f32; 2]>, pub vec: Option<Vec<f32>> }
pub struct IndexRecord { pub v: u32, pub hash: String, pub model: String, pub title: String,
    pub source: String, pub status: String, pub reason: Option<String>, pub vectors: bool, pub chunks: Vec<Chunk> }
pub struct SearchHit { pub hash: String, pub title: String, pub snippet: String,
    pub chunk_ts: Option<[f32; 2]>, pub badges: Vec<String>, pub score: f32 }
```

```rust
// src/search/extract.rs
pub struct Extracted { pub chunks: Vec<RawChunk>, pub source: &'static str }
pub struct RawChunk { pub kind: &'static str, pub text: String, pub ts: Option<[f32; 2]> }
pub fn extract(path: &Path, name: &str, mime: &str, category: &str) -> Result<Extracted, Fail>;
pub fn chunk_text(text: &str) -> Vec<String>;         // ~800 chars, boundaries, max 64
pub fn html_to_text(html: &str) -> String;
```

```rust
// src/search/embed.rs
pub struct Embedder { /* sessions, tokenizer */ }
impl Embedder {
    pub fn load(dir: &Path) -> Result<Self, Fail>;
    pub fn embed_text(&self, text: &str, is_query: bool) -> Result<Vec<f32>, Fail>; // 256-d normalized
    pub fn embed_image(&self, path: &Path, title: &str) -> Result<Vec<f32>, Fail>;
}
// src/search/rerank.rs
pub struct Reranker { /* session, tokenizer */ }
impl Reranker { pub fn load(dir: &Path) -> Result<Self, Fail>;
    pub fn score(&self, query: &str, passages: &[String]) -> Result<Vec<f32>, Fail>; }
// src/search/asr.rs
pub struct Asr { /* tinyasr Models */ }
impl Asr { pub fn load(dir: &Path) -> Result<Self, Fail>;
    pub fn transcribe(&self, pcm: &[f32]) -> Result<Vec<Segment>, Fail>; }
pub struct Segment { pub text: String, pub ts: [f32; 2] }
// src/search/audio.rs
pub fn decode_to_16k_mono(path: &Path, max_secs: f32, mut on_window: impl FnMut(&[f32], f32) -> Result<(), Fail>) -> Result<f32, Fail>;
pub fn parse_wav_16k(bytes: &[u8]) -> Result<Vec<f32>, Fail>;
```

---

### Task 1: Dependencies, manifest, models folder and downloader

**Files:**
- Modify: `Cargo.toml`, `src/lib.rs`
- Create: `src/search/mod.rs` (config + types only), `src/search/models.rs`
- Test: `src/search/models.rs` `#[cfg(test)]`

**Interfaces:**
- Produces: `SearchConfig`, `Fail`, `IndexRecord`, `Chunk`, `SearchHit` (above); `models::{MODELS, ModelSpec, ManifestFile, model_files(dir, id), model_state(dir, id) -> ModelState, ready_count, hf_url(base, spec, file), download(base, dir, id, on_progress) -> Result<(), Fail>, is_owned_default(dir) -> bool, default_models_dir() -> PathBuf}`.

- [ ] **Step 1:** Add to `Cargo.toml`:
```toml
ort = "2.0.0-rc.15"
tokenizers = "1.0"
tinyasr = "0.1.0"
image = { version = "0.25", default-features = false, features = ["jpeg", "png", "webp", "gif", "bmp", "tiff"] }
pdf-extract = "0.12"
zip = { version = "2", default-features = false, features = ["deflate"] }
flate2 = "1"
symphonia = { version = "0.6", default-features = false, features = ["mp3", "aac", "isomp4", "ogg", "vorbis", "opus", "wav", "flac", "aiff"] }
```
Check `ort`'s `download-binaries` default feature builds offline (it downloads ONNX Runtime at build time; `cargo build` needs network once). `reqwest` is already in `Cargo.lock` as a transitive dep — add it explicitly with `default-features = false, features = ["stream"]` if not directly usable. Add `pub mod search;` to `src/lib.rs`.

- [ ] **Step 2:** Write model spec table in `models.rs`:
```rust
pub struct ManifestFile { pub remote: &'static str, pub local: &'static str, pub size: u64, pub sha256: &'static str, pub gz: bool }
pub struct ModelSpec { pub id: &'static str, pub label: &'static str, pub repo: &'static str, pub revision: &'static str, pub license: &'static str, pub files: &'static [ManifestFile] }
```
Values (from spec §"Model set"):
- `embed`: repo `onnx-community/embeddinggemma-2-ONNX`, rev `daa72c51243991dfcaf9f9137d2c573d8f7790c0`, files:
  - `onnx/model_q4.onnx` → `model_q4.onnx` 490742 `f9eeba97acddf139b8ee2ddf04bc30dceafa88de93fadf74d7644e0d61a477a9`
  - `onnx/model_q4.onnx_data` → `model_q4.onnx_data` 174028800 `c3975f2d1ab7a1878ae31a7d7a9b7804a827aff3800b60dfceafce21cac3df49`
  - `onnx/vision_encoder_q4.onnx` → `vision_encoder_q4.onnx` 159400 `7ea284226d4938f0ad921ab091f1d80a9ca699aa802984ef5cd5eec4f4761d96`
  - `onnx/vision_encoder_q4.onnx_data` → `vision_encoder_q4.onnx_data` 108957696 `0a9d6c927334f152a33dd90874f65d6ea5228999abe6a450d3f7813677fa704c`
  - `tokenizer.json` 32170510 `4d777ef5bdc1aa36227abdfb77c3e49e7b9c892d16e1b6bda41c393504828be4`
  - `config.json` 5031 `8d011bfe08b5e345bbe0b81e5c6fd02c381920b345b986047bc2a33ce7b90d1d`
  - `tokenizer_config.json` 1599 `17bd5d6e9364ca49a534e1502076593317c298d4a663623091ed45388f004874`
  - `preprocessor_config.json` 560 `9344893f8d0573a46ebb2ca54c03f56d044cea194c8dcfb1f4d652240ac21daa`
  - `processor_config.json` 1788 `168f6a08522f3ce5dea596d94d003af2fd691742d4f41fe1f9d8cce76bfbf69c`
- `rerank`: repo `Xenova/ms-marco-MiniLM-L-6-v2`, rev `a09144355adeed5f58c8ed011d209bf8ee5a1fec`, files:
  - `onnx/model_quantized.onnx` → `model_quantized.onnx` 23143499 `e9d8ebf845c413e981c175bfe49a3bfa9b3dcce2a3ba54875ee5df5a58639fbe`
  - `tokenizer.json` 711396 `d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66`
  - `tokenizer_config.json` 1242 `0b29c7bfc889e53b36d9dd3e686dd4300f6525110eaa98c76a5dafceb2029f53`
  - `config.json` 824 `d827779a72d27ae68cf878a6fc2e954542663fe21ca515d9f4783fc96be2d37e`
- `asr`: repo `TelegramMessenger/TinyASR`, rev `0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239`, files:
  - `models/en-es-it-pt.tzf.gz` → `en-es-it-pt.tzf` 32201841 `7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20` gz
  - `models/silero_vad.onnx.gz` → `silero_vad.onnx` 1936861 `4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13` gz
- `hf_url(base, spec, file) = format!("{base}/{}/resolve/{}/{}", spec.repo, spec.revision, file.remote)`; base from `<models-dir>/sources.json` `hf_base_url`, default `https://huggingface.co`. Missing/malformed `sources.json` → default (warn once).
- `default_models_dir()`: macOS `$HOME/Library/Application Support/PhotoSync/models`; other `$XDG_DATA_HOME|$HOME/.local/share/PhotoSync/models`.
- `download()`: for each file not present with matching size: `GET` streaming to `<local>.part`, sha256 while writing, verify size+sha, gunzip if `gz` to final, rename; report `(file_idx, bytes_done, bytes_total)`.

- [ ] **Step 3:** Tests:
```rust
#[test] fn hf_url_uses_revision_and_base_override() { assert_eq!(hf_url("http://m/hf", &MODELS[0], &MODELS[0].files[0]), "http://m/hf/onnx-community/embeddinggemma-2-ONNX/resolve/daa72c51243991dfcaf9f9137d2c573d8f7790c0/onnx/model_q4.onnx"); }
#[test] fn sources_json_override_and_bad_json_falls_back() { /* tempdir with sources.json */ }
#[test] fn model_state_missing_when_file_absent_and_ready_when_sizes_match() { /* create sparse files? use small fake spec via helper model_files_with */ }
#[test] fn owned_true_only_for_default_dir() { }
```
- [ ] **Step 4:** `cargo test search::models` passes; commit `feat(search): model manifest, folder layout and downloader`.

---

### Task 2: Append-only index

**Files:** Create `src/search/index.rs`; Test in-file.

**Interfaces:**
- Consumes `IndexRecord`, `Chunk`.
- Produces: `SearchIndex::open(path) -> io::Result<SearchIndex>`, `last_by_hash(&self) -> &HashMap<String, IndexRecord>`, `append(&mut self, rec: &IndexRecord) -> io::Result<()>` (writes JSON line, updates map), `reset(&mut self) -> io::Result<()>` (truncate file + clear map), `vectors(&self) -> Vec<(&str, &[f32])>` (chunks with `vec`), `stats(&self) -> (indexed: usize, skipped: usize, failed: usize)`.

- [ ] **Step 1:** Test: write 2 records (one `indexed` with 2 chunks, one `skipped`), reopen, `last_by_hash` has both with vectors intact (f32 round-trip via base64 of little-endian bytes in JSON field `vec`). Second append for same hash replaces the in-memory entry; file has 2 lines; replay keeps last.
- [ ] **Step 2:** Implement (serde derive on `IndexRecord`/`Chunk`; `vec` serialized as base64 string via a small `serde(with)` helper using `base64` crate `Engine`).
- [ ] **Step 3:** `cargo test search::index`; commit `feat(search): append-only index with replay`.

---

### Task 3: Text extraction and chunking

**Files:** Create `src/search/extract.rs`; fixtures `tests/fixtures/search/{note.txt,page.html,doc.docx,paper.pdf}`; Test in-file.

**Interfaces:**
- Produces (above): `extract`, `chunk_text`, `html_to_text`; internal `extract_text_file`, `extract_pdf`, `extract_zip_xml`.

- [ ] **Step 1:** Tests:
```rust
#[test] fn chunk_text_splits_on_boundaries_and_caps_64() { let s = "para one. ".repeat(200); let c = chunk_text(&s); assert!(c.len() <= 64); assert!(c.iter().all(|x| x.chars().count() <= 1200)); assert!(c[0].starts_with("para one.")); }
#[test] fn html_strips_tags_and_script() { assert_eq!(html_to_text("<p>Hi <b>there</b><script>x()</script></p>").trim(), "Hi there"); }
#[test] fn extracts_txt_html_docx_pdf() { /* each fixture yields a chunk containing a known word */ }
#[test] fn empty_or_scanned_pdf_is_skipped_with_reason() { /* fixture with no text or fake bytes -> Err(Fail::Decode) */ }
```
Create fixtures in the test (tiny docx built with `zip` in the test, tiny PDF literal or minimal handcrafted; a real tiny PDF may be generated in test via raw bytes if `pdf-extract` accepts a minimal xref — if too fiddly, check a fixture committed from an existing repo PDF).
- [ ] **Step 2:** Implement dispatch by MIME/extension list from the spec table: image → `RawChunk { kind: "image", text: filename, ts: None }`; text-like → read first 1 MB lossy, strip HTML for html/htm/xml, `chunk_text`; pdf → `pdf_extract::extract_text_from_mem(&bytes)` mapped to `Fail::Decode`; docx/odt → `zip::ZipArchive` read `word/document.xml`/`content.xml`, strip tags; audio/video → `Err` marker? No — extract handles non-media text only; media handled in Task 4 (`extract` takes category+mime and for audio/video returns empty chunks with `source: "media"` so the engine calls audio::decode + asr).
- [ ] **Step 3:** `cargo test search::extract`; commit `feat(search): document text extraction and chunking`.

---

### Task 4: Audio decode and TinyASR wrapper

**Files:** Create `src/search/audio.rs`, `src/search/asr.rs`; fixture tiny 16 kHz WAV in test.

**Interfaces:**
- Produces: `decode_to_16k_mono`, `parse_wav_16k`, `Asr::{load, transcribe}` (TinyASR `Models::load(Files { asr, vad })`, `Transcription` iterator over ~10 s windows; segments grouped ~800 chars with `[start, end]`), `asr::available(dir) -> bool`, `segment_chunks(segs: &[Segment]) -> Vec<RawChunk>` (kind `"spoken"`).

- [ ] **Step 1:** Tests:
  - `parse_wav_16k`: build a 0.5 s sine WAV in test → 8000 samples, amplitude close.
  - `decode_to_16k_mono`: decode the same WAV via Symphonia → 16 kHz mono f32, windows callback invoked with total secs ≈ 0.5.
  - `wav_non_pcm_or_stereo_rejected`: 8-bit/odd chunk → `Fail::Decode`.
  - `#[ignore] fn tinyasr_transcribes_fixture()`: requires `--models-dir` env `FILESERVER_TEST_MODELS`; transcribe a short spoken WAV → non-empty text; run manually after model download.
- [ ] **Step 2:** Implement: Symphonia probe with `all` features listed; resample to 16 kHz mono with linear interpolation (shortcut: linear resample is adequate for speech/ASR and audio embedding; upgrade to band-limited sinc if speech accuracy needs it — note in code). TinyASR: unzipped `.tzf` + `silero_vad.onnx` read as bytes, `Models::load`, `Transcription::new`/`Session` per docs.rs; cap 4 h.
- [ ] **Step 3:** `cargo test search::audio search::asr`; commit `feat(search): audio decoding and TinyASR transcription`.

---

### Task 5: EmbeddingGemma-2 encoders

**Files:** Create `src/search/embed.rs`; Test in-file (gated `#[ignore]` on `FILESERVER_TEST_MODELS`).

**Interfaces:**
- Produces `Embedder::{load, embed_text, embed_image}`; constants `EMBED_MODEL_ID = "embeddinggemma-2-q4"`, `DIM = 256`, `QUERY_PREFIX = "task: search result | query: "`, `DOC_PREFIX = |title, text| format!("title: {title} | text: {text}")`.

- [ ] **Step 1 (spike, do first):** Download the embed model into a temp models dir (run `cargo run --bin fileserver -- --models-dir /tmp/psmodels ...` after Task 6 or a small `examples/probe_ort.rs` that prints `session.inputs()/outputs()` names+dtypes+shapes for `model_q4.onnx` and `vision_encoder_q4.onnx`). Record actual input names in a comment; map them in load. This resolves the spec's open "vision input wiring" risk.
- [ ] **Step 2:** Implement text path: `tokenizers::Tokenizer::from_file(tokenizer.json)`; encode `prefix + text` with truncation to 2048 tokens, `input_ids` + `attention_mask` (+ `token_type_ids` if the graph lists it); run session; take the `sentence_embedding` output (or output[1] per model card), mean-pool if the graph returns token embeddings; slice `[..256]`, L2-normalize.
- [ ] **Step 3:** Implement image path: `image::open` → resize so long edge ≤ 896 keeping aspect (`image::imageops::FilterType::Triangle`), convert RGB, rescale 1/255, patchify 16 px with pooling 3 per `processor_config.json`; feed the vision encoder graph → projected image embeddings → text model graph with image tokens per the graph's input names; return 256-d L2-normalized. Title text is stored as the chunk text, not concatenated into the vector.
- [ ] **Step 4:** Tests (ignored unless `FILESERVER_TEST_MODELS` set):
```rust
#[test] #[ignore] fn text_similarity_ranks_related_higher() { /* "beach sunset" query closer to "sunset over the sea" than "quarterly tax form" */ }
#[test] #[ignore] fn image_embedding_matches_caption_query() { /* fixture jpg of a cat vs query "a cat" > "a car" */ }
#[test] fn truncation_dim_is_256_and_norm_is_one() { /* pure helper truncate_normalize */ }
```
- [ ] **Step 5:** `cargo test search::embed` (non-ignored) passes; commit `feat(search): EmbeddingGemma-2 text and vision encoders`.

---

### Task 6: Reranker

**Files:** Create `src/search/rerank.rs`; Test in-file (`#[ignore]` gated).

**Interfaces:** `Reranker::load(dir)` (from `rerank-minilm-l6/`), `score(query, passages)` → logits (use `output[0][i]` raw logits, order desc), truncation 512 tokens, batch ≤ 32.

- [ ] **Step 1:** Load: `tokenizers` with `tokenizer.json`; `ort` session `model_quantized.onnx`; inputs `input_ids`, `attention_mask`, `token_type_ids`.
- [ ] **Step 2:** Tests: unit test with a fake identity scorer for the batched-order helper; ignored real test: `score("beach sunset", ["sunset over the sea", "tax form"])` ranks 0 > 1.
- [ ] **Step 3:** commit `feat(search): MiniLM cross-encoder reranker`.

---

### Task 7: Fusion and ranking

**Files:** Create `src/search/rank.rs`; Test in-file.

**Interfaces:** `rank_candidates(query, candidates: &[Candidate], filters: &Filters, top: usize) -> Vec<Scored>`; `Candidate { hash, title, chunk_text, kind, ts, vec: Option<&[f32]>, lex_filename: bool }`; `Filters { device: Option<String>, kind: Option<String>, visible: HashSet<String> }`; `lexical_score(query, title, text) -> f32`; `cosine(a, b) -> f32`; `derive_badges(kind) -> Vec<String>`; `snippet(text, query) -> String`.

- [ ] **Step 1:** Tests:
```rust
#[test] fn lexical_term_match_weights_filename_over_text() { assert!(lexical_score("beach", "beach.jpg", "") > lexical_score("beach", "a.jpg", "the beach")); }
#[test] fn fusion_prefers_cosine_when_lex_is_zero() { /* 0.65*cos + 0.35*lex */ }
#[test] fn unknown_or_empty_kind_is_all_and_audio_maps_to_audio() { /* kind=audio -> only audio; kind=documents includes audio */ }
#[test] fn bin_or_not_visible_hashes_are_dropped() { }
#[test] fn filename_only_mode_uses_literal_substring() { }
```
- [ ] **Step 2:** Implement per spec §5 steps 2–6: best chunk per hash, visibility filter, top 30 distinct hashes, `mode` strings `hybrid|lexical|filename`, snippets centered on first matched term (≤160 chars).
- [ ] **Step 3:** `cargo test search::rank`; commit `feat(search): hybrid lexical+vector fusion and filters`.

---

### Task 8: Engine facade, worker, backfill and status

**Files:** Create `src/search/mod.rs` (full); Test in-file.

**Interfaces:**
- `SearchEngine::new(cfg: SearchConfig, store: &Store) -> Arc<SearchEngine>`: opens/creates `<dest>/search/index.jsonl`, spawns worker thread; `new` returns immediately.
- `enqueue(&self, slug: &str, stored_as: &str, hash: &str)` (non-blocking).
- `status(&self) -> serde_json::Value` (`ready`, `models` per id `ready|missing|invalid|downloading`, `indexed`, `pending`, `skipped`, `failed`, `dim`, `mode_state`).
- `models_list(&self) -> Vec<serde_json::Value>` + `download_model(id) -> Result<(), String>` + `remove_model(id) -> Result<(), String>` (owned only) + `reindex()`.
- `search(&self, query: &str, filters: Filters, limit: usize) -> serde_json::Value` (sync, called via `spawn_blocking` from handler).
- `voice_search(&self, wav: &[u8], filters: Filters, limit: usize) -> Result<serde_json::Value, (StatusCode, String)>`.
- Worker job loop: `Job::Index { slug, stored_as, hash, path, name, mime, category }`; extraction → media (audio/video) → ASR if ready else `unavailable_model` (with chunks empty) → embed per chunk if `embed` ready (text prefixes; image via vision) else store `vectors:false` → append record. Backfill pass on startup: for every `Store::list` entry whose hash has no record or `!vectors` (and embed ready) or `status == unavailable_model` (and missing model now ready) enqueue. Re-check when a model finishes downloading.

- [ ] **Step 1:** Pure-logic unit tests: `chunks_to_record` (prefix/source mapping), `should_reindex(record, models_ready)` truth table (missing, skipped, vectors false with embed ready, model mismatch), `visible_hashes(store)` excludes bin (use existing `Store::list`).
- [ ] **Step 2:** Implement worker with `std::sync::mpsc`, `Mutex<HashSet<String>> in_flight`, `Arc<Mutex<SearchIndex>>`, atomic counters; one job at a time; `ort` intra-op threads = `min(4, available_parallelism-1)`; image file > 40 MB → skipped `too_large`.
- [ ] **Step 3:** Test: with `models_dir` empty, `new` + `enqueue` a txt file → after polling status ≤ 5 s, record exists with `vectors:false` and `status:indexed` (text chunk stored, no model needed for extraction) — proves worker runs without models. `search("note")` returns it via lexical mode with `models_missing` containing `embed`.
- [ ] **Step 4:** `cargo test search::` passes; commit `feat(search): engine worker, backfill and status`.

---

### Task 9: Server wiring, endpoints, CLI flags

**Files:** Modify `src/http_api.rs`, `src/main.rs`, `src/lib.rs`; Create `tests/search_api.rs`.

**Interfaces:**
- `AppState { store, index_path, search: Option<Arc<SearchEngine>> }`.
- `main.rs`: flags `--models-dir PATH`, `--no-search`; derive `owned_models_dir = (resolved == default_models_dir())`; construct `SearchEngine::new` unless `--no-search`; pass into both `router` states (main listener + `--local-http`).
- Notify helper `fn notify_indexed(st: &AppState, slug: &str, r: &RecordResult) { if !r.duplicate { if let Some(e) = &st.search { e.enqueue(slug, &r.stored_as, &r.hash); } } }` called in `grpc_upload_chunk`, `upload_handler`, `admin_import_handler`, `admin_save_handler` (after successful `record`), and `bin_restore_handler` (after restore, re-enqueue the restored entry's hash/name).
- Routes (under root router): `api/search` GET, `api/search/voice` POST, `api/search/status` GET, `api/search/models` GET, `api/search/models/{id}/download` POST, `api/search/models/{id}` DELETE, `api/search/reindex` POST. Bump body limit for voice? Salvo default accepts; reject > 2 MB by reading body with a cap (existing `read_grpc_request` pattern or `req.payload().await`).

- [ ] **Step 1:** `tests/search_api.rs` (degraded mode, `--no-search` off but temp models dir empty; copy the existing `start_server()` harness pattern from `tests/transport_api.rs`):
  - `search_without_models_returns_filename_hits`: register, upload `note.txt` via `/api/upload`, wait up to 5 s polling `/api/search/status` until `pending == 0`, then `GET /api/search?q=note&device=u` → 1 hit, `mode: "filename"`, `models_missing: ["embed","rerank","asr"]`.
  - `search_voice_without_asr_returns_503`.
  - `search_models_endpoints_are_loopback_only` (non-loopback guard covered by code path; assert route exists and returns JSON).
  - `search_kind_filter_and_bin_exclusion`: delete file to bin → search returns 0 hits.
- [ ] **Step 2:** Run `cargo test --test search_api -- --test-threads=1` and existing `cargo test -- --test-threads=1`; commit `feat(search): /api/search endpoints, flags and upload notification`.

---

### Task 10: Voice endpoint + WAV contract

**Files:** Modify `src/http_api.rs` (voice handler), `src/search/mod.rs` (`voice_search`); Test in `tests/search_api.rs`.

- [ ] **Step 1:** `POST /api/search/voice?device=&all=1&kind=`: content-type must start with `audio/wav` (else 400 `{ok:false,"error":"expected audio/wav"}`), body ≤ 2 MB (else 413), `parse_wav_16k` → `Fail::Decode` → 400; empty/silent audio → `{ok:true, transcript:"", results:[]}`; asr missing → 503 `{ok:false, error:"speech model not installed"}`; otherwise transcript + `search(transcript, filters, limit)` merged into `{ok:true, transcript, results, mode}`.
- [ ] **Step 2:** Tests: 400 non-wav; 413 oversize; 503 without asr; silence wav (when asr present ignore).
- [ ] **Step 3:** commit `feat(search): voice search endpoint`.

---

### Task 11: Desktop UI, IPC and bundle

**Files:** Modify `desktop/index.html`, `src/bin/deskapp.rs`, `scripts/build-dmg.sh`.

- [ ] **Step 1:** `deskapp.rs`: pass `--models-dir <config.models_dir | default>` to the spawned server (extend `Ctx` / `cmd_start`); add IPC commands `search_models` (GET `/api/search/models`), `search_model_download` (POST), `search_model_remove` (DELETE), `search_reindex` (POST), `choose_models_folder` (`pick_folder` then save `models_dir` into `config.json` and restart). Add `models_dir` to `status` payload.
- [ ] **Step 2:** `scripts/build-dmg.sh`: add `<key>NSMicrophoneUsageDescription</key><string>Photo Sync uses the microphone for voice search.</string>` to Info.plist.
- [ ] **Step 3:** `desktop/index.html`:
  - Files view: replace `fileSearch` client filter with debounced (300 ms) `GET ${localUrl}/api/search?q=…&all=1&kind=${kind}`; render snippet line + badge; `Enter` with empty result falls back to old substring filter when `models_missing` non-empty. When query empty → existing `renderFiles()` list.
  - Mic button beside search (`aria-label="Voice search"`): `getUserMedia({audio:true})` + `AudioContext` → capture PCM via `ScriptProcessorNode` (or AudioWorklet) → mono 16 kHz resample → 16-bit WAV encoder (~25 lines) → `POST ${localUrl}/api/search/voice?all=1&kind=` with `audio/wav`; stop after 30 s or second click; states idle / listening (timer) / transcribing; transcript fills the box; errors toast ("Microphone unavailable", "Didn't catch that — try again."). Feature-detect `navigator.mediaDevices?.getUserMedia`; if unavailable hide the button.
  - Settings: new "Search & AI" card — model rows from `GET /api/search/models` (label, size, license, state, Download / Remove buttons, progress bar), models folder path + Change… button, status line from `/api/search/status` (indexed/pending/skipped), Rebuild index button. Warm-paper tokens.
- [ ] **Step 4:** Build `cargo build --bin deskapp`; run headless Chrome check of `desktop/index.html` with mock IPC for the new card and search rows; commit `feat(desktop): semantic search, voice search and model management`.

---

### Task 12: Phone UI

**Files:** Modify `assets/index.html`.

- [ ] **Step 1:** Files tab: search row (`input[type=search]` + mic button, `aria-label`) above the list. Query calls `GET /api/search?q=&device=${state.device}&kind=${kind}`; results replace list until cleared (× button); each row shows existing thumb + name + muted snippet/badge; tap opens existing viewer (`openFileViewer`). Mic: same WebAudio → WAV capture, `POST /api/search/voice?device=…`; show "Listening…" and transcript. When `models_missing` includes `embed`: muted line "Search limited to file names — ask the owner to install AI models." Missing microphone permission → toast "Microphone unavailable".
- [ ] **Step 2:** Commit `feat(phone): semantic and voice search in Files tab`.

---

### Task 13: End-to-end verification and docs

- [ ] **Step 1:** Download models via a temp models dir (`--models-dir /tmp/psmodels`; call the downloader through the running server's `/api/search/models/{id}/download` loopback) or copy them; run `cargo test -- --test-threads=1` plus ignored `FILESERVER_TEST_MODELS=/tmp/psmodels cargo test search:: -- --ignored`.
- [ ] **Step 2:** Live check on this Mac: upload a JPEG, a PDF and a 3 s spoken WAV/MP4 through the phone UI or `/api/upload`; wait for status `indexed`; `curl '/api/search?q=beach%20sunset&device=…'` → relevant hit with snippet; `curl --data-binary @voice.wav -H 'content-type: audio/wav' '/api/search/voice?device=…'` → transcript + results; desktop and phone (headless Chrome) screenshots; verify degraded mode (empty models dir) still searches filenames.
- [ ] **Step 3:** Update `README.md` (feature row, flags table `--models-dir`/`--no-search`, API table) and `docs/superpowers/specs/2026-12-31-requirements-progress.md` (new requirement rows). Commit `docs: AI search usage, flags and requirement record`.

---

## Self-review notes

- Spec coverage: models folder/download/remove/owned → Task 1, 8, 11; index → 2; extraction table → 3, 4; embedding/vision → 5; rerank → 6; fusion/filters/modes → 7; worker/backfill/status → 8; endpoints/flags/notify → 9; voice → 10; desktop → 11; phone → 12; verification/docs → 13. `kind=audio` covered in Task 7; `unavailable_model` two-stage covered in Task 8.
- Review-focus tests are placed in Tasks 7 (bin exclusion, kinds), 9 (degraded mode, bin), 10 (bad WAV, oversize, missing asr), 3 (empty/scanned PDF), 5 (path: manifest names are fixed strings).
- Open risk carried to Task 5 Step 1: exact ONNX input names for the Gemma-2 vision path — spike before implementing.
