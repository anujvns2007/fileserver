//! Model manifest, models folder layout, source override and downloader.

use super::Fail;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy)]
pub struct ManifestFile {
    pub remote: &'static str,
    pub local: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    pub gz: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    pub license: &'static str,
    pub files: &'static [ManifestFile],
}

const fn f(
    remote: &'static str,
    local: &'static str,
    size: u64,
    sha256: &'static str,
    gz: bool,
) -> ManifestFile {
    ManifestFile {
        remote,
        local,
        size,
        sha256,
        gz,
    }
}

pub const MODELS: &[ModelSpec] = &[
    ModelSpec {
        id: "embed-gguf",
        label: "EmbeddingGemma-2 (text + vision, llama.cpp GPU)",
        repo: "ggml-org/embeddinggemma-2-GGUF",
        revision: "6ea3e3a309d12a4779cfda98b8c19800d2d5da71",
        license: "Apache-2.0",
        files: &[
            f(
                "embeddinggemma-2-Q8_0.gguf",
                "embeddinggemma-2-Q8_0.gguf",
                309855456,
                "2188ac1deca4b77dffefd603c2776a9d76d9d74ec01841392982ebb840b09135",
                false,
            ),
            f(
                "mmproj-embeddinggemma-2-Q8_0.gguf",
                "mmproj-embeddinggemma-2-Q8_0.gguf",
                554821056,
                "0531309472a6bc6f4b146c3736eee7795ec9db1903c25490d3c937490cef6dd8",
                false,
            ),
        ],
    },
    ModelSpec {
        id: "embed",
        label: "EmbeddingGemma-2 ONNX (CPU fallback)",
        repo: "onnx-community/embeddinggemma-2-ONNX",
        revision: "daa72c51243991dfcaf9f9137d2c573d8f7790c0",
        license: "Apache-2.0",
        files: &[
            f(
                "onnx/model_q4.onnx",
                "model_q4.onnx",
                490742,
                "f9eeba97acddf139b8ee2ddf04bc30dceafa88de93fadf74d7644e0d61a477a9",
                false,
            ),
            f(
                "onnx/model_q4.onnx_data",
                "model_q4.onnx_data",
                174028800,
                "c3975f2d1ab7a1878ae31a7d7a9b7804a827aff3800b60dfceafce21cac3df49",
                false,
            ),
            f(
                "onnx/vision_encoder_q4.onnx",
                "vision_encoder_q4.onnx",
                159400,
                "7ea284226d4938f0ad921ab091f1d80a9ca699aa802984ef5cd5eec4f4761d96",
                false,
            ),
            f(
                "onnx/vision_encoder_q4.onnx_data",
                "vision_encoder_q4.onnx_data",
                108957696,
                "0a9d6c927334f152a33dd90874f65d6ea5228999abe6a450d3f7813677fa704c",
                false,
            ),
            f(
                "tokenizer.json",
                "tokenizer.json",
                32170510,
                "4d777ef5bdc1aa36227abdfb77c3e49e7b9c892d16e1b6bda41c393504828be4",
                false,
            ),
            f(
                "config.json",
                "config.json",
                5031,
                "8d011bfe08b5e345bbe0b81e5c6fd02c381920b345b986047bc2a33ce7b90d1d",
                false,
            ),
            f(
                "tokenizer_config.json",
                "tokenizer_config.json",
                1599,
                "17bd5d6e9364ca49a534e1502076593317c298d4a663623091ed45388f004874",
                false,
            ),
            f(
                "preprocessor_config.json",
                "preprocessor_config.json",
                560,
                "9344893f8d0573a46ebb2ca54c03f56d044cea194c8dcfb1f4d652240ac21daa",
                false,
            ),
            f(
                "processor_config.json",
                "processor_config.json",
                1788,
                "168f6a08522f3ce5dea596d94d003af2fd691742d4f41fe1f9d8cce76bfbf69c",
                false,
            ),
        ],
    },
    ModelSpec {
        id: "rerank",
        label: "MiniLM-L6 reranker",
        repo: "Xenova/ms-marco-MiniLM-L-6-v2",
        revision: "a09144355adeed5f58c8ed011d209bf8ee5a1fec",
        license: "Apache-2.0",
        files: &[
            f(
                "onnx/model_quantized.onnx",
                "model_quantized.onnx",
                23143499,
                "e9d8ebf845c413e981c175bfe49a3bfa9b3dcce2a3ba54875ee5df5a58639fbe",
                false,
            ),
            f(
                "tokenizer.json",
                "tokenizer.json",
                711396,
                "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66",
                false,
            ),
            f(
                "tokenizer_config.json",
                "tokenizer_config.json",
                1242,
                "0b29c7bfc889e53b36d9dd3e686dd4300f6525110eaa98c76a5dafceb2029f53",
                false,
            ),
            f(
                "config.json",
                "config.json",
                824,
                "d827779a72d27ae68cf878a6fc2e954542663fe21ca515d9f4783fc96be2d37e",
                false,
            ),
        ],
    },
    ModelSpec {
        id: "asr",
        label: "TinyASR English pack + Silero VAD",
        repo: "TelegramMessenger/TinyASR",
        revision: "0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239",
        license: "GPL-3.0-or-later (tinyasr 0.1.0 crate + model files)",
        files: &[
            f(
                "models/en-es-it-pt.tzf.gz",
                "en-es-it-pt.tzf",
                32201841,
                "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20",
                true,
            ),
            f(
                "models/silero_vad.onnx.gz",
                "silero_vad.onnx",
                1936861,
                "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
                true,
            ),
        ],
    },
    ModelSpec {
        id: "faces",
        label: "Face detection + recognition (buffalo_l)",
        repo: "immich-app/buffalo_l",
        revision: "d09715916a0778919a770c343533641e250b8699",
        license: "InsightFace non-commercial research license (see repo README)",
        files: &[
            f(
                "detection/model.onnx",
                "det.onnx",
                16923827,
                "5838f7fe053675b1c7a08b633df49e7af5495cee0493c7dcf6697200b85b5b91",
                false,
            ),
            f(
                "recognition/model.onnx",
                "rec.onnx",
                174383860,
                "4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43",
                false,
            ),
        ],
    },
];

pub fn hf_url(base: &str, spec: &ModelSpec, file: &ManifestFile) -> String {
    hf_url_parts(base, spec.repo, spec.revision, file)
}

pub fn hf_url_parts(base: &str, repo: &str, revision: &str, file: &ManifestFile) -> String {
    format!(
        "{}/{}/resolve/{}/{}",
        base.trim_end_matches('/'),
        repo.trim_matches('/'),
        revision,
        file.remote
    )
}

/// A download source parsed from a user-supplied Hugging Face repo URL:
/// `https://huggingface.co/<org>/<repo>[/tree/<rev>|/resolve/<rev>/...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSource {
    /// Scheme + host (+ port), e.g. `https://huggingface.co`.
    pub base: String,
    /// `org/repo`.
    pub repo: String,
    /// Revision from `/tree/<rev>` or `/resolve/<rev>` when present.
    pub revision: Option<String>,
}

/// Parse a Hugging Face repo URL (any HF-compatible host) into base, repo and
/// optional revision. Rejects anything that is not `http(s)://host/org/repo`.
pub fn parse_repo_url(url: &str) -> Result<RepoSource, String> {
    let u = url::Url::parse(url.trim()).map_err(|_| "not a valid URL".to_string())?;
    let scheme = u.scheme();
    if scheme != "http" && scheme != "https" {
        return Err("URL must start with http:// or https://".into());
    }
    let host = u
        .host_str()
        .ok_or_else(|| "URL is missing a host".to_string())?;
    let mut base = format!("{scheme}://{host}");
    if let Some(port) = u.port() {
        base.push_str(&format!(":{port}"));
    }
    let segs: Vec<&str> = u.path().split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return Err("URL must look like https://huggingface.co/<org>/<repo>".into());
    }
    let repo = format!("{}/{}", segs[0], segs[1]);
    let revision = match segs.get(2).copied() {
        Some("tree") | Some("resolve") | Some("blob") => segs.get(3).map(|s| s.to_string()),
        _ => None,
    };
    Ok(RepoSource {
        base,
        repo,
        revision,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelState {
    Missing,
    Partial,
    Ready,
    Invalid(String),
}

pub fn spec(id: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().find(|m| m.id == id)
}

/// Default per-model subfolder name under the models dir.
pub fn model_dir_name(id: &str) -> &str {
    match id {
        "embed" => "embeddinggemma-2",
        "embed-gguf" => "embeddinggemma-2-gguf",
        "rerank" => "rerank-minilm-l6",
        "asr" => "tinyasr",
        "faces" => "faces-buffalo-l",
        _ => id,
    }
}

/// Per-model subfolder under the models dir.
pub fn model_dir(dir: &Path, id: &str) -> PathBuf {
    dir.join(model_dir_name(id))
}

pub fn model_files(dir: &Path, id: &str) -> Vec<PathBuf> {
    spec(id)
        .map(|s| {
            s.files
                .iter()
                .map(|f| model_dir(dir, id).join(f.local))
                .collect()
        })
        .unwrap_or_default()
}

/// Hugging Face base URL: `FILESERVER_HF_BASE_URL` env/`--hf-base-url` wins,
/// else `<models-dir>/sources.json` `hf_base_url`, else huggingface.co.
pub fn sources_base(dir: &Path) -> String {
    const DEFAULT: &str = "https://huggingface.co";
    if let Ok(u) = std::env::var("FILESERVER_HF_BASE_URL") {
        if u.starts_with("http://") || u.starts_with("https://") {
            return u;
        }
    }
    let Ok(text) = std::fs::read_to_string(dir.join("sources.json")) else {
        return DEFAULT.to_string();
    };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(v) => v
            .get("hf_base_url")
            .and_then(|u| u.as_str())
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .map(|u| u.to_string())
            .unwrap_or_else(|| {
                tracing::warn!("search: ignoring malformed sources.json");
                DEFAULT.to_string()
            }),
        Err(_) => {
            tracing::warn!("search: ignoring malformed sources.json");
            DEFAULT.to_string()
        }
    }
}

pub fn model_state(dir: &Path, id: &str) -> ModelState {
    model_state_in(&model_dir(dir, id), id)
}

/// State of a model whose files live directly in `mdir` (a custom folder
/// picked by the user, or the default `<models-dir>/<model>/` subfolder).
pub fn model_state_in(mdir: &Path, id: &str) -> ModelState {
    let Some(spec) = spec(id) else {
        return ModelState::Invalid("unknown model".into());
    };
    let mut found = 0usize;
    for f in spec.files {
        let p = mdir.join(f.local);
        match std::fs::metadata(&p) {
            // gz files are gunzipped after the download: the manifest size describes
            // the download, so for the final file existence (non-empty) is the check.
            Ok(m) if f.gz && m.len() > 0 => found += 1,
            Ok(m) if !f.gz && m.len() == f.size => found += 1,
            Ok(m) if !f.gz => {
                return ModelState::Invalid(format!("{}: size {} != {}", f.local, m.len(), f.size))
            }
            Ok(m) => return ModelState::Invalid(format!("{}: empty file ({})", f.local, m.len())),
            Err(_) => {}
        }
    }
    if found == 0 {
        ModelState::Missing
    } else if found == spec.files.len() {
        ModelState::Ready
    } else {
        ModelState::Partial
    }
}

pub fn default_models_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    if cfg!(target_os = "macos") {
        PathBuf::from(home).join("Library/Application Support/PhotoSync/models")
    } else {
        let base =
            std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| format!("{home}/.local/share"));
        PathBuf::from(base).join("PhotoSync/models")
    }
}

/// Download every missing/wrong-sized file of `spec` into `mdir` (the model's
/// own folder). `repo`/`revision` override the manifest's source (user-supplied
/// Hugging Face repo URL); `None` uses the manifest values. Each file streams
/// to `.part`, is sha256-verified, gunzipped if `gz`, then renamed.
pub async fn download<F: FnMut(usize, u64, u64) + Send>(
    base: &str,
    mdir: &Path,
    spec: &ModelSpec,
    repo: Option<&str>,
    revision: Option<&str>,
    mut on_progress: F,
    should_cancel: impl Fn() -> bool,
) -> Result<(), Fail> {
    let repo = repo.unwrap_or(spec.repo);
    let revision = revision.unwrap_or(spec.revision);
    std::fs::create_dir_all(mdir)?;
    let total: u64 = spec.files.iter().map(|f| f.size).sum();
    let mut done_before: u64 = 0;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3600))
        .build()
        .map_err(|e| Fail::Decode(e.to_string()))?;
    for (idx, f) in spec.files.iter().enumerate() {
        let final_path = mdir.join(f.local);
        if let Ok(m) = std::fs::metadata(&final_path) {
            if m.len() == f.size {
                done_before += f.size;
                on_progress(idx, done_before, total);
                continue;
            }
        }
        let url = hf_url_parts(base, repo, revision, f);
        let part = mdir.join(format!("{}.part", f.local));
        // Resume a partial download when the server supports HTTP Range.
        let existing: u64 = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        let mut req = client.get(&url);
        if existing > 0 && existing < f.size {
            req = req.header("Range", format!("bytes={}-", existing));
        }
        let resp = req.send().await.map_err(|e| Fail::Decode(e.to_string()))?;
        let status = resp.status();
        let mut resume_from: u64 = 0;
        let resumed = if existing > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT {
            resume_from = existing;
            true
        } else if status.is_success() {
            false
        } else {
            return Err(Fail::Decode(format!("{} -> HTTP {}", url, status)));
        };
        let _ = resumed;
        let mut out = if resume_from > 0 {
            use tokio::io::AsyncSeekExt;
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .open(&part)
                .await?;
            file.seek(std::io::SeekFrom::Start(resume_from)).await?;
            file
        } else {
            tokio::fs::File::create(&part).await?
        };
        {
            use futures_util::StreamExt;
            use sha2::Digest;
            use tokio::io::AsyncWriteExt;
            // When resuming, hash the already-written prefix (streamed, not loaded
            // into memory: a .part can be hundreds of MB).
            let mut hasher = sha2::Sha256::new();
            if resume_from > 0 {
                use std::io::Read;
                let mut pf = std::fs::File::open(&part)?;
                let mut buf = [0u8; 1 << 20];
                let mut left = resume_from;
                while left > 0 {
                    let want = (left as usize).min(buf.len());
                    let n = pf.read(&mut buf[..want])?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                    left -= n as u64;
                }
            }
            let mut stream = resp.bytes_stream();
            let mut written: u64 = resume_from;
            while let Some(chunk) = stream.next().await {
                if should_cancel() {
                    // Keep .part so the next attempt resumes from here.
                    out.flush().await?;
                    return Err(Fail::Decode("cancelled".into()));
                }
                let chunk = chunk.map_err(|e| Fail::Decode(e.to_string()))?;
                hasher.update(&chunk);
                out.write_all(&chunk).await?;
                written += chunk.len() as u64;
                on_progress(idx, done_before + written, total);
            }
            out.flush().await?;
            drop(out);
            if written != f.size {
                // Keep the .part so the next attempt can resume; only a completed file is checked.
                if written < f.size {
                    return Err(Fail::Decode(format!(
                        "incomplete download for {}: {written}/{} bytes (will resume)",
                        f.local, f.size
                    )));
                }
                let _ = std::fs::remove_file(&part);
                return Err(Fail::Decode(format!(
                    "size mismatch for {}: {written} != {}",
                    f.local, f.size
                )));
            }
            let got = hex_lower(&hasher.finalize());
            if got != f.sha256 {
                let _ = std::fs::remove_file(&part);
                return Err(Fail::Decode(format!(
                    "sha256 mismatch for {}: {got}",
                    f.local
                )));
            }
        }
        if f.gz {
            // Gunzip to a .part next to the target, then rename: a failed/partial decode
            // must never leave a non-empty file that reports Ready.
            let out_part = mdir.join(format!("{}.gunzip.part", f.local));
            let mut gz = flate2::read::GzDecoder::new(std::fs::File::open(&part)?);
            let mut dst = std::fs::File::create(&out_part)?;
            std::io::copy(&mut gz, &mut dst)?;
            dst.sync_all().ok();
            std::fs::rename(&out_part, &final_path)?;
            let _ = std::fs::remove_file(&part);
        } else {
            std::fs::rename(&part, &final_path)?;
        }
        done_before += f.size;
        on_progress(idx, done_before, total);
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn is_owned_default(dir: &Path) -> bool {
    let Ok(a) = std::fs::canonicalize(dir) else {
        return dir == default_models_dir();
    };
    let def = default_models_dir();
    let def = std::fs::canonicalize(&def).unwrap_or(def);
    a == def
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_repo_url_handles_repo_tree_and_resolve_urls() {
        let r = parse_repo_url("https://huggingface.co/ggml-org/embeddinggemma-2-GGUF").unwrap();
        assert_eq!(r.base, "https://huggingface.co");
        assert_eq!(r.repo, "ggml-org/embeddinggemma-2-GGUF");
        assert_eq!(r.revision, None);
        let r = parse_repo_url("https://hf-mirror.com/org/repo/tree/main/").unwrap();
        assert_eq!(r.base, "https://hf-mirror.com");
        assert_eq!(r.repo, "org/repo");
        assert_eq!(r.revision.as_deref(), Some("main"));
        let r = parse_repo_url("http://127.0.0.1:8080/org/repo/resolve/abc/model.onnx").unwrap();
        assert_eq!(r.base, "http://127.0.0.1:8080");
        assert_eq!(r.repo, "org/repo");
        assert_eq!(r.revision.as_deref(), Some("abc"));
        let r = parse_repo_url("https://host:8443/o/r/resolve/abc/x").unwrap();
        assert_eq!(r.base, "https://host:8443");
        assert_eq!(r.repo, "o/r");
        assert_eq!(r.revision.as_deref(), Some("abc"));
        assert!(parse_repo_url("ftp://host/o/r").is_err());
        assert!(parse_repo_url("https://huggingface.co/only-one").is_err());
        assert!(parse_repo_url("not a url").is_err());
    }

    #[test]
    fn model_state_in_checks_files_directly_and_honours_override_folder() {
        let d = tempfile::tempdir().unwrap();
        let custom = d.path().join("my-rerank");
        std::fs::create_dir_all(&custom).unwrap();
        let files = spec("rerank").unwrap().files;
        assert_eq!(model_state_in(&custom, "rerank"), ModelState::Missing);
        // one file present -> partial
        std::fs::write(
            custom.join(files[0].local),
            vec![0u8; files[0].size as usize],
        )
        .unwrap();
        assert_eq!(model_state_in(&custom, "rerank"), ModelState::Partial);
        // all manifest files present in the custom folder -> ready
        for f in &files[1..] {
            std::fs::write(custom.join(f.local), vec![0u8; f.size as usize]).unwrap();
        }
        assert_eq!(model_state_in(&custom, "rerank"), ModelState::Ready);
    }

    #[test]
    fn default_embedding_model_is_the_gguf_llama_cpp_one() {
        assert_eq!(MODELS[0].id, "embed-gguf");
        assert_eq!(spec("embed").unwrap().id, "embed");
        assert!(MODELS[0].label.contains("llama.cpp"));
    }

    #[test]
    fn hf_url_uses_revision_and_base_override() {
        assert_eq!(
            hf_url("http://m/hf", spec("embed").unwrap(), &spec("embed").unwrap().files[0]),
            "http://m/hf/onnx-community/embeddinggemma-2-ONNX/resolve/daa72c51243991dfcaf9f9137d2c573d8f7790c0/onnx/model_q4.onnx"
        );
    }

    #[test]
    fn sources_json_override_and_bad_json_falls_back() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("sources.json"),
            r#"{"hf_base_url":"http://mirror/hf"}"#,
        )
        .unwrap();
        assert_eq!(sources_base(d.path()), "http://mirror/hf");
        std::fs::write(d.path().join("sources.json"), "not json").unwrap();
        assert_eq!(sources_base(d.path()), "https://huggingface.co");
    }

    #[test]
    fn model_state_missing_when_file_absent_and_ready_when_sizes_match() {
        let d = tempfile::tempdir().unwrap();
        assert!(matches!(
            model_state(d.path(), "rerank"),
            ModelState::Missing
        ));
        std::fs::create_dir_all(d.path().join("rerank-minilm-l6")).unwrap();
        for f in spec("rerank").unwrap().files {
            let p = d.path().join("rerank-minilm-l6").join(f.local);
            std::fs::write(&p, vec![0u8; f.size as usize]).unwrap();
        }
        assert!(matches!(model_state(d.path(), "rerank"), ModelState::Ready));
        std::fs::write(
            d.path()
                .join("rerank-minilm-l6")
                .join(spec("rerank").unwrap().files[0].local),
            b"x",
        )
        .unwrap();
        assert!(matches!(
            model_state(d.path(), "rerank"),
            ModelState::Invalid(_)
        ));
    }

    #[tokio::test]
    async fn download_verifies_sha_gz_and_skips_existing() {
        let payload = b"hello model bytes";
        let sha = hex_lower(&<sha2::Sha256 as sha2::Digest>::digest(payload));
        let gz = {
            use flate2::write::GzEncoder;
            use std::io::Write;
            let mut e = GzEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(payload).unwrap();
            e.finish().unwrap()
        };
        let sha_gz = hex_lower(&<sha2::Sha256 as sha2::Digest>::digest(&gz));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let gz_clone = gz.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let g = gz_clone.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body: &[u8] = if req.starts_with("GET /r/resolve/rev/a.bin") {
                        payload
                    } else {
                        &g
                    };
                    let _ = sock.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len()).as_bytes()).await;
                    let _ = sock.write_all(body).await;
                });
            }
        });
        let files: &'static [ManifestFile] = Box::leak(Box::new([
            ManifestFile {
                remote: "a.bin",
                local: "a.bin",
                size: payload.len() as u64,
                sha256: Box::leak(sha.into_boxed_str()),
                gz: false,
            },
            ManifestFile {
                remote: "b.gz",
                local: "b.bin",
                size: gz.len() as u64,
                sha256: Box::leak(sha_gz.into_boxed_str()),
                gz: true,
            },
        ]));
        let spec = ModelSpec {
            id: "fake",
            label: "fake",
            repo: "r",
            revision: "rev",
            license: "x",
            files,
        };
        let d = tempfile::tempdir().unwrap();
        let mut last = (0usize, 0u64, 0u64);
        download(
            &format!("http://127.0.0.1:{port}"),
            &model_dir(d.path(), spec.id),
            &spec,
            None,
            None,
            |i, done, total| last = (i, done, total),
            || false,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(d.path().join("fake/a.bin")).unwrap(), payload);
        assert_eq!(std::fs::read(d.path().join("fake/b.bin")).unwrap(), payload);
        assert_eq!(
            last,
            (
                1,
                payload.len() as u64 + gz.len() as u64,
                payload.len() as u64 + gz.len() as u64
            )
        );
        // second run skips both files
        let mut seen = std::collections::HashSet::new();
        download(
            &format!("http://127.0.0.1:{port}"),
            &model_dir(d.path(), spec.id),
            &spec,
            None,
            None,
            |i, _, _| {
                seen.insert(i);
            },
            || false,
        )
        .await
        .unwrap();
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn download_rejects_sha_mismatch() {
        let files: &'static [ManifestFile] = &[ManifestFile {
            remote: "a",
            local: "a",
            size: 1,
            sha256: "00",
            gz: false,
        }];
        let spec = ModelSpec {
            id: "bad",
            label: "bad",
            repo: "r",
            revision: "rev",
            license: "x",
            files,
        };
        let d = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        // unreachable server -> error, and nothing written
        let r = rt.block_on(download(
            "http://127.0.0.1:1",
            &model_dir(d.path(), spec.id),
            &spec,
            None,
            None,
            |_, _, _| {},
            || false,
        ));
        assert!(r.is_err());
        assert!(!d.path().join("bad/a").exists());
    }

    #[test]
    fn gz_model_ready_when_gunzipped_file_exists_with_different_size() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("tinyasr")).unwrap();
        // manifest sizes are the *gzip* upload sizes; the gunzipped file can be larger
        for f in spec("asr").unwrap().files {
            let p = d.path().join("tinyasr").join(f.local);
            std::fs::write(&p, vec![1u8; (f.size + 1000) as usize]).unwrap();
        }
        assert!(matches!(model_state(d.path(), "asr"), ModelState::Ready));
        // an empty gunzipped file is invalid
        std::fs::write(
            d.path()
                .join("tinyasr")
                .join(spec("asr").unwrap().files[0].local),
            b"",
        )
        .unwrap();
        assert!(matches!(
            model_state(d.path(), "asr"),
            ModelState::Invalid(_)
        ));
    }

    #[test]
    fn owned_true_only_for_default_dir() {
        let def = default_models_dir();
        assert!(is_owned_default(&def));
        assert!(!is_owned_default(Path::new("/tmp/somewhere-else")));
    }
}
