# AI Search — handoff / remaining work

Status as of 2026-12-31 (main @ 535c33f + non-AI hardening commits). The AI
search feature is **implemented and tested in degraded mode**; the items below
are what the AI-search owner still needs to do.

## Must do next
1. **Download the real models and verify end-to-end** (~340 MB, needs network
   to huggingface.co or a mirror via `<models-dir>/sources.json`):
   - `embed` (EmbeddingGemma-2 q4 text + vision), `rerank` (MiniLM-L6), `asr`
     (TinyASR en/es/it/pt + Silero VAD). UI: Settings → Search & AI → Download;
     or `cargo run --example download_models -- <dir> all`.
   - Run the model-gated tests: `FILESERVER_TEST_MODELS=<dir> cargo test search:: -- --ignored`.
   - Live checks: phrase → photo (vision), phrase → PDF/DOCX text, spoken WAV →
     `/api/search/voice` → transcript + hits; verify `mode: "hybrid"` and
     `models_missing` is empty.
   - Most likely breakage: ONNX input names/shapes for `model_q4.onnx` and
     `vision_encoder_q4.onnx`, and the image patch preprocessing.
2. **Record verification** in `docs/superpowers/specs/2026-12-31-requirements-progress.md`
   row 36 (currently states degraded-only verified).

## Privacy / index control (not built yet)
- `POST /api/search/forget` (loopback or owner-scoped): remove one hash from
  `search/index.jsonl` (rewrite compacted file) and expose it per file in desktop.
- Global "disable indexing" setting (skip `enqueue`, keep lexical filename search).
- Re-embed when the embedding model changes: `IndexRecord.model` is stored but
  nothing triggers re-index on model swap — backfill should treat
  `rec.model != embed::EMBED_MODEL_ID` as stale.
- Per-file size/duration budget: images > 40 MB already skipped; add a minutes
  cap for long video/audio (current `decode_to_16k_mono` max is 4 h).

## Smaller polish
- Resumable downloads are implemented (HTTP Range); surface "resume" progress
  distinctly from fresh downloads.
- `sources.json` mirror + offline error copy in the Settings model card.
- Model download cancel button (currently no cancel once started).

## Already done (do not redo)
- `src/search/` module, index, extract, audio decode (Symphonia 0.6), ASR
  wrapper, embeddings, rerank, fusion/ranking, engine worker + backfill, API
  (`/api/search`, `/voice`, `/status`, models list/download/remove, reindex),
  desktop and phone search + mic UI, Settings → Search & AI, model manifest +
  sha256 + gz, degraded mode, tests (`search_api.rs`, unit tests).
- Login rate limiter, quotas, disk guard, Argon2 passwords, logging, CI.
