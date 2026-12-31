use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::LlamaModel;
use std::num::NonZeroU32;
use std::time::Instant;
fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "/tmp/ggmodels/embeddinggemma-2-gguf".into());
    let backend = LlamaBackend::init().unwrap();
    let model = LlamaModel::load_from_file(&backend, format!("{dir}/embeddinggemma-2-Q8_0.gguf"), &LlamaModelParams::default().with_n_gpu_layers(999)).unwrap();
    let t0 = Instant::now();
    for _ in 0..3 {
        let cparams = LlamaContextParams::default().with_n_ctx(NonZeroU32::new(2048)).with_n_batch(2048).with_n_threads(4).with_embeddings(true);
        let mut ctx = model.new_context(&backend, cparams).unwrap();
        let toks = model.vocab().tokenize(b"task: search result | query: a cat", true, true);
        let mut batch = llama_cpp_2::llama_batch::LlamaBatch::new(toks.len(), 1);
        for (i, t) in toks.iter().enumerate() { batch.add(*t, i as i32, &[0], i + 1 == toks.len()).unwrap(); }
        ctx.decode(&mut batch).unwrap();
        let e = ctx.embeddings_seq_ith(0).unwrap();
        println!("ctx+embed len={} ({:.2}s)", e.len(), t0.elapsed().as_secs_f32());
    }
    let t1 = Instant::now();
    for _ in 0..5 {
        let cparams = LlamaContextParams::default().with_n_ctx(NonZeroU32::new(2048)).with_n_batch(2048).with_n_threads(4).with_embeddings(true);
        let _ctx = model.new_context(&backend, cparams).unwrap();
    }
    println!("ctx create only: {:.3}s each", t1.elapsed().as_secs_f32() / 5.0);
}
