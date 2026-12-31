//! Dev helper: download search models into a target models dir.
//! Usage: cargo run --example download_models -- <dir> [embed|rerank|asr|all]
use fileserver::search::models::{download, model_dir, sources_base, spec, MODELS};
#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(
        args.get(1)
            .cloned()
            .unwrap_or_else(|| "/tmp/psmodels".into()),
    );
    let which = args.get(2).cloned().unwrap_or_else(|| "all".into());
    std::fs::create_dir_all(&dir).unwrap();
    let base = sources_base(&dir);
    for m in MODELS {
        if which != "all" && which != m.id {
            continue;
        }
        let _ = spec(m.id);
        println!("downloading {} from {}", m.id, base);
        let r = download(
            &base,
            &model_dir(&dir, m.id),
            m,
            None,
            None,
            |i, done, total| {
                if done == total || done % (50 * 1024 * 1024) < 1024 * 1024 {
                    println!("  {} file {i}: {done}/{total}", m.id);
                }
            },
            || false,
        )
        .await;
        println!("{} -> {:?}", m.id, r);
    }
}
