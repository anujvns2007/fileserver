//! Probe: llama.cpp GGUF EmbeddingGemma-2 text + image embeddings vs ONNX.
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::mtmd::{MtmdBitmap, MtmdContext, MtmdContextParams, MtmdInputText, mtmd_default_marker};
use std::num::NonZeroU32;
use std::time::Instant;

fn norm(v: &[f32]) -> Vec<f32> {
    let mut out: Vec<f32> = v.iter().take(256).copied().collect();
    let n = out.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 { for x in &mut out { *x /= n; } }
    out
}
fn dot(a: &[f32], b: &[f32]) -> f32 { a.iter().zip(b).map(|(x, y)| x * y).sum() }

fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "/tmp/ggmodels/embeddinggemma-2-gguf".into());
    let img = std::env::args().nth(2).unwrap_or_else(|| "/tmp/ps-e2e-cat.jpg".into());
    let backend = LlamaBackend::init().unwrap();
    let t0 = Instant::now();
    let mparams = LlamaModelParams::default().with_n_gpu_layers(999);
    let model = LlamaModel::load_from_file(&backend, format!("{dir}/embeddinggemma-2-Q8_0.gguf"), &mparams).unwrap();
    println!("model load {:.2}s n_embd={} n_embd_out={} n_layer={}", t0.elapsed().as_secs_f32(), model.n_embd(), model.n_embd_out(), model.n_layer());
    let mk_ctx = || {
        let cparams = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(2048))
            .with_n_batch(2048)
            .with_n_threads(4)
            .with_embeddings(true);
        model.new_context(&backend, cparams).unwrap()
    };
    let mut ctx = mk_ctx();
    let text_embed = |ctx: &mut llama_cpp_2::context::LlamaContext, text: &str| -> Vec<f32> {
        let toks = model.vocab().tokenize(text.as_bytes(), true, true);
        let mut batch = llama_cpp_2::llama_batch::LlamaBatch::new(toks.len(), 1);
        for (i, t) in toks.iter().enumerate() {
            batch.add(*t, i as i32, &[0], i + 1 == toks.len()).unwrap();
        }
        ctx.decode(&mut batch).unwrap();
        ctx.embeddings_seq_ith(0).unwrap().to_vec()
    };
    for (q, a, b) in [("task: search result | query: beach sunset", "title: none | text: sunset over the sea", "title: none | text: quarterly tax form")] {
        let t = Instant::now();
        let qv = norm(&text_embed(&mut ctx, q));
        let av = norm(&text_embed(&mut ctx, a));
        let bv = norm(&text_embed(&mut ctx, b));
        println!("text embed x3 {:.2}s dim={} related={:.3} unrelated={:.3}", t.elapsed().as_secs_f32(), qv.len(), dot(&qv, &av), dot(&qv, &bv));
    }
    let t = Instant::now();
    let qv = norm(&text_embed(&mut ctx, "task: search result | query: a cat"));
    let cv = norm(&text_embed(&mut ctx, "task: search result | query: a car"));
    println!("query embeds {:.2}s", t.elapsed().as_secs_f32());
    // Image via mtmd
    let t = Instant::now();
    let mut mm = MtmdContext::init_from_file(&format!("{dir}/mmproj-embeddinggemma-2-Q8_0.gguf"), &model, &MtmdContextParams { use_gpu: true, ..MtmdContextParams { use_gpu: true, print_timings: false, n_threads: 4, media_marker: std::ffi::CString::new(mtmd_default_marker()).unwrap(), image_min_tokens: std::env::var("IMG_TOKENS").ok().and_then(|v| v.parse().ok()).unwrap_or(-1), image_max_tokens: std::env::var("IMG_TOKENS").ok().and_then(|v| v.parse().ok()).unwrap_or(-1) } }).unwrap();
    println!("mtmd init {:.2}s support_vision={}", t.elapsed().as_secs_f32(), mm.support_vision());
    let bmp = MtmdBitmap::from_file(&mm, &img, false).unwrap();
    let marker = mtmd_default_marker();
    let prompt = match std::env::var("PROMPT").ok().as_deref() { Some("bare") => marker.to_string(), Some("line") => format!("{marker}\n"), _ => format!("\n\n{marker}\n\n") };
    let chunks = mm.tokenize(MtmdInputText { text: prompt, add_special: true, parse_special: true }, &[&bmp]).unwrap();
    println!("image chunks: n={} tokens={} pos={}", chunks.len(), chunks.total_tokens(), chunks.total_positions());
    let t = Instant::now();
    let mut ctx2 = mk_ctx();
    let n_past = chunks.eval_chunks(&mut mm, &mut ctx2, 0, 0, 2048, true).unwrap();
    println!("eval chunks n_past={} {:.2}s", n_past, t.elapsed().as_secs_f32());
    let iv = norm(ctx2.embeddings_seq_ith(0).unwrap());
    println!("image dim={} cat={:.3} car={:.3}", iv.len(), dot(&iv, &qv), dot(&iv, &cv));
    for q in ["a cat", "a car", "an animal", "a dog", "a beach", "a sunset", "a bird"] {
        let qe = norm(&text_embed(&mut ctx, &format!("task: search result | query: {q}")));
        println!("  q={q:10} score={:.3}", dot(&iv, &qe));
    }
    let t = Instant::now();
    let iv2 = norm(ctx2.embeddings_seq_ith(0).unwrap());
    let _ = iv2;
    let _ = t;
}
