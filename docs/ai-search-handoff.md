# AI Search — handoff / remaining work

Status as of 2026-12-31 (after the llama.cpp GGUF backend, desktop mic/download
fixes, voice-stream flicker fix and the open-items pass below). The AI search feature is **implemented and verified end-to-end** with the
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

## Done in the latest pass (open items closed)
- **Privacy / index control**: `POST /api/search/forget` (loopback, removes one hash
  from `search/index.jsonl` by rewriting the compacted file) + a per-row **Forget**
  button on desktop search results; global **indexing toggle**
  (`GET/POST /api/search/settings`, persisted to `<dest>/search/settings.json`,
  loaded at engine start, gates `enqueue_job`, re-enabling triggers backfill).
- **Model management polish**: download **Cancel** (`POST /api/search/models/{id}/cancel`;
  keeps `.part` so the next attempt resumes via HTTP Range), per-model error text and
  "resumed" hint in the Settings card (offline/network errors suggest the mirror),
  and a **Download mirror** field in Settings backed by `sources.json`'s `hf_base_url`.
- **Voice transcript flicker fixed**: live words render in a dedicated line
  (`#voiceLive` desktop / `#mVoiceLive` phone); the search box is set only on the
  final transcript.
- Desktop app bundle rebuilt from `main` with all of the above.

## Remaining work
- Desktop microphone capture inside WKWebView on macOS should be re-verified by
  hand with a real macOS app launch (the loopback secure-context page and wry
  permission handler are in place; headless checks show `isSecureContext` and
  `navigator.mediaDevices` present).
- Optional: expose `hf_base_url` also as a CLI flag/env var; currently Settings or
  hand-editing `<models-dir>/sources.json` is the interface.
