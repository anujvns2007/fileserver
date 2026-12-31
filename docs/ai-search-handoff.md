# AI Search — handoff / remaining work

Status as of 2026-12-31 (after the llama.cpp GGUF backend + desktop mic/download
fixes). The AI search feature is **implemented and verified end-to-end** with the
real models (ONNX and llama.cpp GGUF backends). What follows is what remains.

## Done since the first handoff (do not redo)
- **Models downloaded + end-to-end verified** (ONNX q4 text+vision, MiniLM-L6
  reranker, TinyASR + Silero VAD): phrase → photo (`a cat` → `cat_photo.jpg`,
  `mode: hybrid`), phrase → document, spoken WAV → `/api/search/voice` →
  transcript + hits, uploaded m4a transcribed → spoken-word hits with timestamps.
  Model-gated tests pass: `FILESERVER_TEST_MODELS=<dir> cargo test --lib search:: -- --ignored`.
- **llama.cpp GGUF embedder backend** (`src/search/embed_llama.rs`): EmbeddingGemma-2
  Q8_0 + mmproj through llama.cpp with Metal/Vulkan/CUDA features; ~10–20× faster
  image embedding than the ONNX CPU path; auto-selected when the `embed-gguf`
  model (`<models-dir>/embeddinggemma-2-gguf/`) is installed, or forced with
  `FILESERVER_EMBED_BACKEND=gguf|onnx`. ONNX vision can use CoreML via
  `FILESERVER_VISION_GPU=1` (measured slower on the dynamic-shape tower → opt-in).
- **Re-embed on model/backend change**: index records carry the active backend's
  model id (`chosen_model_id`), `should_reindex_for` treats a different id as
  stale, and backfill re-embeds without re-extracting (two-stage).
- **Desktop voice search**: the shell now loads the UI from the loopback HTTP
  origin (`/desktop`, a secure context) and grants microphone permission via the
  wry permission handler, so `navigator.mediaDevices` exists and the mic button
  shows in the Files toolbar.
- **Desktop model download for large models**: the >50 MB confirm used
  `window.confirm()`, which the macOS webview (wry) does not implement — large
  models (embed, embed-gguf) silently never started. Replaced with an inline
  two-step confirm; rebuild the app bundle to pick it up.
- Resumable downloads (HTTP Range, streamed prefix hash), atomic gunzip, per-file
  budgets (images > 40 MB skipped, audio/video capped at 4 h).

## Remaining work
### Privacy / index control (not built)
- `POST /api/search/forget` (loopback or owner-scoped): remove one hash from
  `search/index.jsonl` (rewrite compacted file) and expose it per file in desktop.
- Global "disable indexing" setting (skip `enqueue`, keep lexical filename search).
### Model management polish
- Download cancel button (no cancel once started); optionally surface a distinct
  "resuming…" progress state.
- `sources.json` mirror field + offline error copy in the Settings model card.
### Smaller items
- Requirements record rows 36–40: keep the verification notes current (done as of
  this session; see `docs/superpowers/specs/2026-12-31-requirements-progress.md`).
- Desktop app bundle (`scripts/build-dmg.sh`) must be rebuilt and released from
  the current `main` so users get the mic/download fixes (needs cmake + network
  for the `llama-cpp-2` git dependency).
