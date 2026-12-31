use fileserver::search::embed::Embedder;
use std::path::Path;
use std::time::Instant;
fn main() {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/tmp/psmodels/embeddinggemma-2".into());
    let img = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "/tmp/ps-e2e-cat.jpg".into());
    let t0 = Instant::now();
    let e = Embedder::load(Path::new(&dir)).unwrap();
    println!(
        "load {:.2}s vision_gpu={}",
        t0.elapsed().as_secs_f32(),
        e.vision_gpu
    );
    for i in 0..3 {
        let t = Instant::now();
        let v = e.embed_image(Path::new(&img), "photo.jpg").unwrap();
        println!(
            "image {i} {:.2}s norm={:.3}",
            t.elapsed().as_secs_f32(),
            v.iter().map(|x| x * x).sum::<f32>().sqrt()
        );
    }
    let t = Instant::now();
    let q = e.embed_text("a cat", true).unwrap();
    println!(
        "text query {:.2}s dim={}",
        t.elapsed().as_secs_f32(),
        q.len()
    );
}
