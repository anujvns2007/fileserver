//! EmbeddingGemma-2 via llama.cpp (GGUF, GPU-accelerated through Metal/Vulkan/CUDA).
//!
//! Models (`<models-dir>/embeddinggemma-2-gguf/`):
//!   embeddinggemma-2-Q8_0.gguf        text model (arch gemma-embedding2)
//!   mmproj-embeddinggemma-2-Q8_0.gguf multimodal projector (vision tower + embedding)
//!
//! Text: BOS-tokenized prompt (query gets the search task prefix, docs get the
//! `title: … | text: …` prefix), one decode, pooled `embeddings_seq_ith(0)` (768-d).
//! Image: bare media-marker prompt (the reference processor's image-only input),
//! mtmd tokenize + eval, pooled embedding. Vectors are truncated to 256-d and
//! re-normalized (same Matryoshka truncation as the ONNX path).

use super::embed::{doc_prefix, truncate_normalize, QUERY_PREFIX};
use super::Fail;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::mtmd::{
    mtmd_default_marker, MtmdBitmap, MtmdContext, MtmdContextParams, MtmdInputText,
};
use std::num::NonZeroU32;
use std::path::Path;

pub const EMBED_GGUF_MODEL_ID: &str = "embeddinggemma-2-q8-gguf";
pub const GGUF_DIR: &str = "embeddinggemma-2-gguf";
pub const GGUF_TEXT_FILE: &str = "embeddinggemma-2-Q8_0.gguf";
pub const GGUF_MMPROJ_FILE: &str = "mmproj-embeddinggemma-2-Q8_0.gguf";

const N_CTX: u32 = 2048;

/// One llama.cpp backend per process (`LlamaBackend::init` errors on a second call).
static LLAMA_BACKEND: std::sync::OnceLock<LlamaBackend> = std::sync::OnceLock::new();

fn llama_backend() -> Result<&'static LlamaBackend, Fail> {
    if let Some(b) = LLAMA_BACKEND.get() {
        return Ok(b);
    }
    match LlamaBackend::init() {
        Ok(b) => Ok(LLAMA_BACKEND.get_or_init(|| b)),
        Err(e) => {
            if let Some(existing) = LLAMA_BACKEND.get() {
                return Ok(existing);
            }
            Err(Fail::Decode(format!("llama backend: {e}")))
        }
    }
}

pub struct LlamaEmbedder {
    model: LlamaModel,
    /// MtmdContext borrows the model pointer internally; kept in a Mutex because
    /// `eval_chunks` needs `&mut` and embed calls come from Arc<Embedder>.
    mm: std::sync::Mutex<Option<MtmdContext>>,
    gpu_layers: u32,
}

// LlamaModel/MtmdContext are Send+Sync; a fresh LlamaContext is created per call
// under the embed mutex.
pub fn gguf_files_present(dir: &Path) -> bool {
    dir.join(GGUF_TEXT_FILE).is_file() && dir.join(GGUF_MMPROJ_FILE).is_file()
}

impl LlamaEmbedder {
    pub fn load(dir: &Path) -> Result<Self, Fail> {
        if !gguf_files_present(dir) {
            return Err(Fail::MissingModel("embed"));
        }
        let backend = llama_backend()?;
        // Offload everything to the GPU when a backend device exists; llama.cpp
        // silently keeps layers on CPU when no GPU backend was compiled in.
        let gpu_layers = if std::env::var("FILESERVER_LLAMA_CPU").ok().as_deref() == Some("1") {
            0
        } else {
            999
        };
        let mparams = LlamaModelParams::default().with_n_gpu_layers(gpu_layers);
        let model = LlamaModel::load_from_file(backend, dir.join(GGUF_TEXT_FILE), &mparams)
            .map_err(|e| Fail::Decode(format!("gguf load: {e}")))?;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1))
            .unwrap_or(1)
            .clamp(1, 4) as i32;
        let marker = mtmd_default_marker();
        // Image token budget: gemma-4 supports 70/140/280/560/1120 soft tokens; the
        // reference processor uses up to 280. -1 keeps the mmproj default.
        let budget: i32 = std::env::var("FILESERVER_GGUF_IMAGE_TOKENS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(-1);
        let mm = MtmdContext::init_from_file(
            dir.join(GGUF_MMPROJ_FILE).to_str().unwrap_or_default(),
            &model,
            &MtmdContextParams {
                use_gpu: gpu_layers > 0,
                print_timings: false,
                n_threads: threads,
                media_marker: std::ffi::CString::new(marker).unwrap(),
                image_min_tokens: budget,
                image_max_tokens: budget,
            },
        )
        .map_err(|e| Fail::Decode(format!("mmproj load: {e}")))?;
        Ok(LlamaEmbedder {
            model,
            mm: std::sync::Mutex::new(Some(mm)),
            gpu_layers,
        })
    }

    /// True when layers were asked to be offloaded (not a runtime check of the device).
    pub fn gpu_requested(&self) -> bool {
        self.gpu_layers > 0
    }

    fn new_ctx(&self) -> Result<LlamaContext<'_>, Fail> {
        let p = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(N_CTX))
            .with_n_batch(N_CTX)
            .with_n_threads(4)
            .with_embeddings(true);
        let backend = llama_backend()?;
        self.model
            .new_context(backend, p)
            .map_err(|e| Fail::Decode(format!("llama ctx: {e}")))
    }

    /// Embed text; `is_query` selects the query task prefix vs document prefix.
    pub fn embed_text(&self, text: &str, is_query: bool) -> Result<Vec<f32>, Fail> {
        let full = if is_query {
            format!("{QUERY_PREFIX}{text}")
        } else {
            text.to_string()
        };
        let mut toks = self.model.vocab().tokenize(full.as_bytes(), true, true);
        if toks.len() > N_CTX as usize - 2 {
            toks.truncate(N_CTX as usize - 2);
        }
        let mut ctx = self.new_ctx()?;
        let mut batch = llama_cpp_2::llama_batch::LlamaBatch::new(toks.len().max(1), 1);
        for (i, t) in toks.iter().enumerate() {
            batch
                .add(*t, i as i32, &[0], i + 1 == toks.len())
                .map_err(|e| Fail::Decode(format!("batch: {e}")))?;
        }
        ctx.decode(&mut batch)
            .map_err(|e| Fail::Decode(format!("gguf decode: {e}")))?;
        let emb = ctx
            .embeddings_seq_ith(0)
            .map_err(|e| Fail::Decode(format!("gguf embed: {e}")))?;
        Ok(truncate_normalize(emb))
    }

    /// Embed an image by pixels; `_title` is not part of the vector.
    pub fn embed_image(&self, path: &Path, _title: &str) -> Result<Vec<f32>, Fail> {
        let mut guard = self.mm.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mm) = guard.as_mut() else {
            return Err(Fail::MissingModel("embed"));
        };
        // HEIC/HEIF are not readable by llama.cpp's stb_image: decode them with the
        // shared decoder (image crate / macOS ImageIO) and pass RGB pixels.
        let bmp = if crate::media::is_heic_ext(path.to_str().unwrap_or_default()) {
            let (rgba, orientation) = crate::media::decode_image(path)
                .map_err(|e| Fail::Decode(format!("image decode: {e}")))?;
            let mut img = image::DynamicImage::ImageRgba8(rgba);
            img.apply_orientation(orientation);
            let rgb = img.to_rgb8();
            MtmdBitmap::from_image_data(rgb.width(), rgb.height(), rgb.as_raw())
                .map_err(|e| Fail::Decode(format!("image bitmap: {e}")))?
        } else {
            MtmdBitmap::from_file(mm, path.to_str().unwrap_or_default(), false)
                .map_err(|e| Fail::Decode(format!("image bitmap: {e}")))?
        };
        let marker = mtmd_default_marker();
        // Reference processor: image-only input is just the media marker (no newlines).
        let chunks = mm
            .tokenize(
                MtmdInputText {
                    text: marker.to_string(),
                    add_special: true,
                    parse_special: true,
                },
                &[&bmp],
            )
            .map_err(|e| Fail::Decode(format!("image tokenize: {e}")))?;
        let mut ctx = self.new_ctx()?;
        chunks
            .eval_chunks(mm, &mut ctx, 0, 0, N_CTX as i32, true)
            .map_err(|e| Fail::Decode(format!("image eval: {e}")))?;
        let emb = ctx
            .embeddings_seq_ith(0)
            .map_err(|e| Fail::Decode(format!("image embed: {e}")))?;
        Ok(truncate_normalize(emb))
    }
}

/// Doc prefix re-export used by tests of this module.
pub fn llama_doc_prefix(title: &str, text: &str) -> String {
    doc_prefix(title, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn gguf_text_similarity_ranks_related_higher() {
        let dir = std::env::var("FILESERVER_TEST_GGUF").expect("FILESERVER_TEST_GGUF");
        let e = LlamaEmbedder::load(Path::new(&dir)).unwrap();
        let q = e.embed_text("beach sunset", true).unwrap();
        let related = e
            .embed_text(&doc_prefix("x.jpg", "sunset over the sea"), false)
            .unwrap();
        let unrelated = e
            .embed_text(&doc_prefix("y.pdf", "quarterly tax form"), false)
            .unwrap();
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        assert!(
            dot(&q, &related) > dot(&q, &unrelated),
            "{} vs {}",
            dot(&q, &related),
            dot(&q, &unrelated)
        );
    }

    #[test]
    #[ignore]
    fn gguf_image_embedding_matches_caption_query() {
        let dir = std::env::var("FILESERVER_TEST_GGUF").expect("FILESERVER_TEST_GGUF");
        let img = std::env::var("FILESERVER_TEST_IMAGE").expect("FILESERVER_TEST_IMAGE");
        let e = LlamaEmbedder::load(Path::new(&dir)).unwrap();
        let v = e.embed_image(Path::new(&img), "photo.jpg").unwrap();
        let cat = e.embed_text("a cat", true).unwrap();
        let car = e.embed_text("a car", true).unwrap();
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        assert!(
            dot(&v, &cat) > dot(&v, &car),
            "{} vs {}",
            dot(&v, &cat),
            dot(&v, &car)
        );
    }
}
