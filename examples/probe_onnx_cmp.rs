use fileserver::search::embed::{doc_prefix, Embedder};
use std::path::Path;
fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "/tmp/psmodels/embeddinggemma-2".into());
    let img = std::env::args().nth(2).unwrap_or_else(|| "/tmp/ps-e2e-cat.jpg".into());
    let e = Embedder::load(Path::new(&dir)).unwrap();
    let iv = e.embed_image(Path::new(&img), "cat.jpg").unwrap();
    for q in ["a cat", "a car", "an animal", "a dog", "a beach", "a sunset", "a bird"] {
        let qe = e.embed_text(q, true).unwrap();
        println!("  q={q:10} score={:.3}", iv.iter().zip(&qe).map(|(a, b)| a * b).sum::<f32>());
    }
    let _ = doc_prefix("x", "y");
}
