//! EmbeddingGemma-2 (q4 ONNX) text + vision encoders.
//!
//! Graph contract (probed from onnx-community/embeddinggemma-2-ONNX @ daa72c51):
//!   vision_encoder_q4.onnx: pixel_values f32 [n_patches, 768], pixel_position_ids i64 [n_patches, 2]
//!                           -> image_features f32 [n_patches, 512]  (tower + projection)
//!   model_q4.onnx: input_ids i64 [1, L], attention_mask i64 [1, L],
//!                  image_features f32 [n_img_tokens, 512], video_features f32 [0, 512],
//!                  audio_features f32 [0, 512]
//!                  -> last_hidden_state f32 [1, L, 768], sentence_embedding f32 [1, 768]
//!
//! Image preprocessing mirrors Gemma4ImageProcessor: aspect-preserving resize to a
//! multiple of pooling*patch (48 px) under max_patches = 280*9, patchify 16x16
//! row-major HWC, positions (col,row), soft tokens = patches/9.

use super::Fail;
use std::path::Path;

pub const EMBED_MODEL_ID: &str = "embeddinggemma-2-q4";
pub const DIM: usize = 256;
pub const QUERY_PREFIX: &str = "task: search result | query: ";
pub fn doc_prefix(title: &str, text: &str) -> String {
    format!("title: {title} | text: {text}")
}

/// Truncate to DIM and L2-normalize (Matryoshka requires re-normalizing after slicing).
pub fn truncate_normalize(v: &[f32]) -> Vec<f32> {
    let mut out: Vec<f32> = v.iter().take(DIM).copied().collect();
    let norm = out.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in &mut out {
            *x /= norm;
        }
    }
    out
}

pub struct OnnxEmbedder {
    text: std::sync::Mutex<ort::session::Session>,
    vision: std::sync::Mutex<ort::session::Session>,
    tokenizer: tokenizers::Tokenizer,
    image_token_id: i64,
    boi_id: i64,
    eoi_id: i64,
    eos_id: i64,
    vision_inputs: Vec<String>,
    /// True when the vision encoder runs on the GPU (CoreML) rather than CPU.
    pub vision_gpu: bool,
}

pub const PATCH_SIZE: u32 = 16;
pub const POOLING: u32 = 3;
pub const MAX_SOFT_TOKENS: u32 = 280;
const MAX_SEQ_TOKENS: usize = 2048;

/// Whether the vision encoder should try the GPU (CoreML) execution provider.
/// Disabled by FILESERVER_VISION_CPU=1 and in tests (deterministic CPU numbers).
fn vision_gpu_enabled() -> bool {
    // Measured on macOS (Q4, M-series): CoreML EP on the dynamic-shape vision tower
    // was ~4.4–5.2 s per image vs ~4.0 s CPU, so GPU is opt-in for now.
    // FILESERVER_VISION_GPU=1 enables it; CPU is the default.
    std::env::var("FILESERVER_VISION_GPU").ok().as_deref() == Some("1")
}

impl OnnxEmbedder {
    pub fn load_onnx(dir: &Path) -> Result<Self, Fail> {
        let env = super::ort_env()?;
        let intra = std::thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1))
            .unwrap_or(1)
            .clamp(1, 4);
        let mk = |file: &str, gpu: bool| -> Result<ort::session::Session, Fail> {
            let p = dir.join(file);
            if !p.exists() {
                return Err(Fail::MissingModel("embed"));
            }
            let mut b =
                ort::session::Session::builder(env).map_err(|e| Fail::Decode(e.to_string()))?;
            b = b
                .with_auto_device(if gpu {
                    ort::session::builder::AutoDevicePolicy::PreferGPU
                } else {
                    ort::session::builder::AutoDevicePolicy::PreferCPU
                })
                .map_err(|e| Fail::Decode(e.to_string()))?
                .with_intra_threads(intra)
                .map_err(|e| Fail::Decode(e.to_string()))?
                .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
                .map_err(|e| Fail::Decode(e.to_string()))?;
            if gpu {
                // Explicit CoreML makes the failure mode visible and lets us fall back.
                #[cfg(feature = "coreml")]
                {
                    b = b
                        .with_execution_providers([ort::ep::CoreML::default()
                            .with_compute_units(ort::ep::coreml::ComputeUnits::CPUAndGPU)
                            .with_model_format(ort::ep::coreml::ModelFormat::MLProgram)
                            .build()])
                        .map_err(|e| Fail::Decode(e.to_string()))?;
                }
            }
            b.commit_from_file(&p)
                .map_err(|e| Fail::Decode(format!("load {file}: {e}")))
        };
        let text = mk("model_q4.onnx", false)?;
        // Vision encoding is the one hot path (seconds per photo on CPU): try GPU first.
        let mut vision_gpu = false;
        let vision = if vision_gpu_enabled() {
            match mk("vision_encoder_q4.onnx", true) {
                Ok(s) => {
                    vision_gpu = true;
                    s
                }
                Err(e) => {
                    tracing::warn!(
                        "search: vision encoder GPU load failed ({e}); falling back to CPU"
                    );
                    mk("vision_encoder_q4.onnx", false)?
                }
            }
        } else {
            mk("vision_encoder_q4.onnx", false)?
        };
        let vision_inputs = vision
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        let tokenizer = tokenizers::from_file(dir.join("tokenizer.json"))
            .map_err(|e| Fail::Decode(format!("tokenizer: {e}")))?;
        let id = |tok: &str| -> Result<i64, Fail> {
            tokenizer
                .token_to_id(tok)
                .map(|v| v as i64)
                .ok_or_else(|| Fail::Decode(format!("tokenizer missing {tok}")))
        };
        let image_token_id = id("<|image|>")?;
        let boi_id = id("<|image>")?;
        let eoi_id = id("<image|>")?;
        let eos_id = id("<eos>")?;
        Ok(OnnxEmbedder {
            text: std::sync::Mutex::new(text),
            vision: std::sync::Mutex::new(vision),
            tokenizer,
            image_token_id,
            boi_id,
            eoi_id,
            eos_id,
            vision_inputs,
            vision_gpu,
        })
    }

    fn encode_ids(&self, text: &str) -> Result<Vec<i64>, Fail> {
        let opts = tokenizers::EncodeOptions::default();
        let enc = self
            .tokenizer
            .encode(text, &opts)
            .wait()
            .map_err(|e| Fail::Decode(format!("encode: {e}")))?
            .into_iter()
            .next()
            .ok_or_else(|| Fail::Decode("empty encoding".into()))?;
        Ok(enc.ids().iter().map(|&x| x as i64).collect())
    }

    fn run_text(&self, ids: &[i64], image_features: Option<&[f32]>) -> Result<Vec<f32>, Fail> {
        let n = ids.len();
        let ids_t = ort::value::Tensor::from_array((vec![1i64, n as i64], ids.to_vec()))
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let mask_t = ort::value::Tensor::from_array((vec![1i64, n as i64], vec![1i64; n]))
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let n_img = image_features.map(|f| f.len() / 512).unwrap_or(0);
        let img_t = ort::value::Tensor::from_array((
            vec![n_img as i64, 512],
            image_features.map(|f| f.to_vec()).unwrap_or_default(),
        ))
        .map_err(|e| Fail::Decode(e.to_string()))?;
        let empty = ort::value::Tensor::from_array((vec![0i64, 512], Vec::<f32>::new()))
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let empty2 = ort::value::Tensor::from_array((vec![0i64, 512], Vec::<f32>::new()))
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let mut sess = self.text.lock().unwrap_or_else(|p| p.into_inner());
        let outputs = sess
            .run(ort::inputs![
                "input_ids" => ids_t,
                "attention_mask" => mask_t,
                "image_features" => img_t,
                "video_features" => empty,
                "audio_features" => empty2,
            ])
            .map_err(|e| Fail::Decode(format!("embed run: {e}")))?;
        let (_, data) = outputs["sentence_embedding"]
            .try_extract_tensor::<f32>()
            .map_err(|e| Fail::Decode(e.to_string()))?;
        Ok(truncate_normalize(data))
    }

    /// Embed text; `is_query` selects the query task prefix vs document prefix.
    pub fn embed_text(&self, text: &str, is_query: bool) -> Result<Vec<f32>, Fail> {
        let full = if is_query {
            format!("{QUERY_PREFIX}{text}")
        } else {
            text.to_string()
        };
        let mut ids = self.encode_ids(&full)?;
        if ids.len() > MAX_SEQ_TOKENS {
            ids.truncate(MAX_SEQ_TOKENS);
        }
        // Ensure a trailing eos (Gemma post-processor adds it, keep it if present).
        if ids.last() != Some(&self.eos_id) {
            if ids.len() == MAX_SEQ_TOKENS {
                ids.pop();
            }
            ids.push(self.eos_id);
        }
        self.run_text(&ids, None)
    }

    /// Embed an image by pixels (no text prefix); `title` is not part of the vector.
    pub fn embed_image(&self, path: &Path, _title: &str) -> Result<Vec<f32>, Fail> {
        let (pixel_values, positions, n_patches, soft_tokens) = self.preprocess_image(path)?;
        let features = self.run_vision(pixel_values, positions, n_patches)?;
        let n_img = soft_tokens;
        if features.len() != n_img * 512 {
            return Err(Fail::Decode(format!(
                "vision features len {} != {}*512",
                features.len(),
                n_img
            )));
        }
        // Prompt: two newlines, BOI, n image placeholders, EOI, two newlines.
        let mut ids: Vec<i64> = Vec::with_capacity(n_img + 8);
        ids.extend(self.encode_ids("\n\n")?);
        ids.push(self.boi_id);
        ids.extend(std::iter::repeat_n(self.image_token_id, n_img));
        ids.push(self.eoi_id);
        ids.extend(self.encode_ids("\n\n")?);
        if ids.last() != Some(&self.eos_id) {
            ids.push(self.eos_id);
        }
        self.run_text(&ids, Some(&features))
    }

    fn run_vision(
        &self,
        pixel_values: Vec<f32>,
        positions: Vec<i64>,
        n_patches: usize,
    ) -> Result<Vec<f32>, Fail> {
        let pv = ort::value::Tensor::from_array((vec![1i64, n_patches as i64, 768], pixel_values))
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let pos = ort::value::Tensor::from_array((vec![1i64, n_patches as i64, 2], positions))
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let mut sess = self.vision.lock().unwrap_or_else(|p| p.into_inner());
        let names = &self.vision_inputs;
        let outputs = if names.len() >= 2 && names[0] == "pixel_position_ids" {
            sess.run(ort::inputs!["pixel_values" => pv, "pixel_position_ids" => pos])
        } else {
            sess.run(ort::inputs!["pixel_values" => pv, "pixel_position_ids" => pos])
        };
        let outputs = outputs.map_err(|e| Fail::Decode(format!("vision run: {e}")))?;
        let (_, data) = outputs["image_features"]
            .try_extract_tensor::<f32>()
            .map_err(|e| Fail::Decode(e.to_string()))?;
        Ok(data.to_vec())
    }

    /// Gemma4 image preprocessing: resize, rescale, patchify, positions.
    fn preprocess_image(&self, path: &Path) -> Result<(Vec<f32>, Vec<i64>, usize, usize), Fail> {
        let img = image::open(path).map_err(|e| Fail::Decode(format!("image open: {e}")))?;
        let (w0, h0) = (img.width(), img.height());
        let (th, tw) = target_size(h0, w0);
        let rgb = if (th, tw) != (h0, w0) {
            image::imageops::resize(
                &img.to_rgb8(),
                tw,
                th,
                image::imageops::FilterType::CatmullRom,
            )
        } else {
            img.to_rgb8()
        };
        let (H, W) = (rgb.height() as usize, rgb.width() as usize);
        let patches_h = H / PATCH_SIZE as usize;
        let patches_w = W / PATCH_SIZE as usize;
        let n_patches = patches_h * patches_w;
        let mut pv = Vec::with_capacity(n_patches * 16 * 16 * 3);
        for ph in 0..patches_h {
            for pw in 0..patches_w {
                for dy in 0..PATCH_SIZE as usize {
                    for dx in 0..PATCH_SIZE as usize {
                        let p = rgb.get_pixel(
                            (pw * PATCH_SIZE as usize + dx) as u32,
                            (ph * PATCH_SIZE as usize + dy) as u32,
                        );
                        for c in 0..3 {
                            pv.push(p.0[c] as f32 / 255.0);
                        }
                    }
                }
            }
        }
        let mut pos = Vec::with_capacity(n_patches * 2);
        for row in 0..patches_h {
            for col in 0..patches_w {
                pos.push(col as i64);
                pos.push(row as i64);
            }
        }
        let soft = n_patches / (POOLING * POOLING) as usize;
        Ok((pv, pos, n_patches, soft))
    }
}

/// Which embedding backend the models folder selects: llama.cpp GGUF (GPU) is the
/// default — selected when installed or forced by `FILESERVER_EMBED_BACKEND=gguf`;
/// ONNX is the CPU fallback when GGUF is not installed or forced with `onnx`.
pub fn chosen_backend_is_gguf(models_dir: &Path) -> bool {
    match std::env::var("FILESERVER_EMBED_BACKEND").ok().as_deref() {
        Some("gguf") => true,
        Some("onnx") => false,
        _ => super::embed_llama::gguf_files_present(&models_dir.join(super::embed_llama::GGUF_DIR)),
    }
}

/// Model id the index records carry for the selected backend.
pub fn chosen_model_id(models_dir: &Path) -> &'static str {
    if chosen_backend_is_gguf(models_dir) {
        super::embed_llama::EMBED_GGUF_MODEL_ID
    } else {
        EMBED_MODEL_ID
    }
}

/// True when the files for the selected embedding backend are installed.
pub fn embed_files_ready(models_dir: &Path) -> bool {
    if chosen_backend_is_gguf(models_dir) {
        super::embed_llama::gguf_files_present(&models_dir.join(super::embed_llama::GGUF_DIR))
    } else {
        true // caller checks onnx model_state separately
    }
}

/// Embedding via an external OpenAI-compatible `/embeddings` endpoint
/// (llama.cpp server, Ollama, vLLM, LM Studio…). Vectors are truncated to
/// DIM and re-normalized like the local backends; image input is sent as an
/// `image_url` data URL when the server accepts multimodal content parts,
/// otherwise the file title is embedded as text.
pub struct ExternalEmbedder {
    client: std::sync::Arc<super::external::ExternalClient>,
    model: String,
    model_id: String,
}

impl ExternalEmbedder {
    pub fn new(base: &str, model: &str) -> Result<Self, Fail> {
        let client = super::external::ExternalClient::new(base)?;
        let model_id = format!("external:{}#{}", base.trim().trim_end_matches('/'), model);
        Ok(ExternalEmbedder {
            client: std::sync::Arc::new(client),
            model: model.to_string(),
            model_id,
        })
    }

    pub fn embed_text(&self, text: &str, is_query: bool) -> Result<Vec<f32>, Fail> {
        let full = if is_query {
            format!("{QUERY_PREFIX}{text}")
        } else {
            text.to_string()
        };
        let vecs = self.client.embed_texts(&self.model, &[full])?;
        let v = vecs
            .into_iter()
            .next()
            .ok_or_else(|| Fail::Decode("external embedding empty".into()))?;
        Ok(truncate_normalize(&v))
    }

    pub fn embed_image(&self, path: &Path, title: &str) -> Result<Vec<f32>, Fail> {
        if let Some(url) = super::external::image_data_url(path) {
            let input = serde_json::json!([{
                "role": "user",
                "content": [{"type": "image_url", "image_url": {"url": url}}]
            }]);
            if let Ok(v) = self.client.embed_raw_input(&self.model, input) {
                return Ok(truncate_normalize(&v));
            }
        }
        // Text-only server: fall back to embedding the title as a document.
        self.embed_text(&doc_prefix(title, title), false)
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }
}

/// Embedding backend: ONNX Runtime (CPU, or CoreML for vision when enabled),
/// llama.cpp GGUF (Metal/Vulkan/CUDA GPU), or an external HTTP endpoint.
/// Same 256-d normalized output contract for the local backends.
pub enum Embedder {
    Onnx(OnnxEmbedder),
    Llama(super::embed_llama::LlamaEmbedder),
    External(ExternalEmbedder),
}

impl Embedder {
    /// Load the embedder from the models folder. Backend selection:
    /// llama.cpp GGUF is the default; `FILESERVER_EMBED_BACKEND=gguf|onnx` forces one;
    /// otherwise GGUF is used when installed, else ONNX (CPU fallback).
    /// `models_dir` is the models root (contains `embeddinggemma-2/` and/or
    /// `embeddinggemma-2-gguf/`); the backend picks its own subfolder.
    /// If GGUF files are present but fail to load, ONNX is tried next.
    pub fn load(models_dir: &Path) -> Result<Self, Fail> {
        Self::load_dirs(
            &models_dir.join(super::embed_llama::GGUF_DIR),
            &models_dir.join("embeddinggemma-2"),
            chosen_backend_is_gguf(models_dir),
        )
    }

    /// Load from explicit folders (per-model custom folders or the default
    /// subfolders). `use_gguf` picks the llama.cpp backend first, then ONNX.
    pub fn load_dirs(gguf_dir: &Path, onnx_dir: &Path, use_gguf: bool) -> Result<Self, Fail> {
        let requested = std::env::var("FILESERVER_EMBED_BACKEND").ok();
        if use_gguf {
            match super::embed_llama::LlamaEmbedder::load(gguf_dir) {
                Ok(l) => return Ok(Embedder::Llama(l)),
                Err(e) if requested.as_deref() == Some("gguf") => return Err(e),
                Err(e) => tracing::warn!("search: gguf embedder failed to load ({e}); trying onnx"),
            }
        }
        Ok(Embedder::Onnx(OnnxEmbedder::load_onnx(onnx_dir)?))
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Embedder::Onnx(_) => "onnx",
            Embedder::Llama(_) => "llama.cpp",
            Embedder::External(_) => "external",
        }
    }

    /// True when the ONNX vision encoder is running on the GPU (CoreML).
    pub fn vision_gpu(&self) -> bool {
        match self {
            Embedder::Onnx(e) => e.vision_gpu,
            Embedder::Llama(l) => l.gpu_requested(),
            Embedder::External(_) => false,
        }
    }

    pub fn embed_text(&self, text: &str, is_query: bool) -> Result<Vec<f32>, Fail> {
        match self {
            Embedder::Onnx(e) => e.embed_text(text, is_query),
            Embedder::Llama(l) => l.embed_text(text, is_query),
            Embedder::External(e) => e.embed_text(text, is_query),
        }
    }

    pub fn embed_image(&self, path: &Path, title: &str) -> Result<Vec<f32>, Fail> {
        match self {
            Embedder::Onnx(e) => e.embed_image(path, title),
            Embedder::Llama(l) => l.embed_image(path, title),
            Embedder::External(e) => e.embed_image(path, title),
        }
    }

    /// Model id used in index records (re-embeds when the backend changes).
    pub fn model_id(&self) -> &str {
        match self {
            Embedder::Onnx(_) => EMBED_MODEL_ID,
            Embedder::Llama(_) => super::embed_llama::EMBED_GGUF_MODEL_ID,
            Embedder::External(e) => e.model_id(),
        }
    }
}

pub fn target_size(h: u32, w: u32) -> (u32, u32) {
    let side_mult = POOLING * PATCH_SIZE;
    let max_patches = MAX_SOFT_TOKENS * POOLING * POOLING;
    let target_px = (max_patches * PATCH_SIZE * PATCH_SIZE) as f64;
    let factor = (target_px / (h as f64 * w as f64)).sqrt();
    let mut th = ((factor * h as f64) / side_mult as f64).floor() as u32 * side_mult;
    let mut tw = ((factor * w as f64) / side_mult as f64).floor() as u32 * side_mult;
    let max_side = (max_patches / (POOLING * POOLING)) * side_mult;
    if th == 0 && tw == 0 {
        return (side_mult, side_mult);
    }
    if th == 0 {
        th = side_mult;
        tw = ((w / h) * side_mult).min(max_side);
    } else if tw == 0 {
        tw = side_mult;
        th = ((h / w) * side_mult).min(max_side);
    }
    // Guarantee non-zero multiples of side_mult.
    (th.max(side_mult), tw.max(side_mult))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_dim_is_256_and_norm_is_one() {
        let v: Vec<f32> = (1..=768).map(|i| i as f32).collect();
        let t = truncate_normalize(&v);
        assert_eq!(t.len(), 256);
        let n: f32 = t.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((n - 1.0).abs() < 1e-5, "norm {n}");
        assert!(truncate_normalize(&[0.0; 768]).iter().all(|x| *x == 0.0));
    }

    #[test]
    fn target_size_matches_gemma4_processor_rules() {
        // h=480,w=640 -> (672, 912) = 42x57 patches = 2394 patches / 9 = 266 soft tokens
        assert_eq!(target_size(480, 640), (672, 912));
        assert_eq!(672 / 16 * (912 / 16) / 9, 266);
        // 224x224 -> (768, 768) = 48x48 patches / 9 = 256 soft tokens
        assert_eq!(target_size(224, 224), (768, 768));
        assert_eq!(768 / 16 * (768 / 16) / 9, 256);
        let (h, w) = target_size(10000, 10);
        assert_eq!(w % 48, 0);
        assert_eq!(h % 48, 0);
        assert!(h >= 48 && w >= 48);
    }

    #[test]
    fn doc_prefix_and_query_prefix() {
        assert_eq!(doc_prefix("a.jpg", "hello"), "title: a.jpg | text: hello");
        assert!(QUERY_PREFIX.starts_with("task: search result | query: "));
        assert_eq!(EMBED_MODEL_ID, "embeddinggemma-2-q4");
    }

    #[test]
    #[ignore]
    fn text_similarity_ranks_related_higher() {
        let dir = std::env::var("FILESERVER_TEST_MODELS").expect("FILESERVER_TEST_MODELS");
        let e = Embedder::load(Path::new(&dir)).unwrap();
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
    fn image_embedding_matches_caption_query() {
        let dir = std::env::var("FILESERVER_TEST_MODELS").expect("FILESERVER_TEST_MODELS");
        let img = std::env::var("FILESERVER_TEST_IMAGE").expect("FILESERVER_TEST_IMAGE");
        let e = Embedder::load(Path::new(&dir)).unwrap();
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
