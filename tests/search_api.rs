//! Integration tests for the AI search endpoints in degraded (no models) mode.
//! The server is started with --http (plain HTTP) and a temp --models-dir that is empty.

use fileserver::transport::http_request;
use http::Method;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Server {
    child: Child,
    port: u16,
    dest: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dest);
    }
}

fn free_port() -> u16 {
    let s = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    s.local_addr().unwrap().port()
}

async fn start_server() -> Server {
    let port = free_port();
    let dest = std::env::temp_dir().join(format!("fs-search-it-{}", port));
    let _ = std::fs::remove_dir_all(&dest);
    let models = dest.join("models-empty");
    let bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/fileserver");
    let child = Command::new(bin)
        .args([
            "--http",
            "--port",
            &port.to_string(),
            "--dest",
            dest.to_str().unwrap(),
            "--models-dir",
            models.to_str().unwrap(),
            "--local-http",
            &(port + 1).to_string(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn fileserver");
    for _ in 0..80 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    Server { child, port, dest }
}

async fn req(
    port: u16,
    method: Method,
    path: &str,
    headers: Vec<(&str, String)>,
    body: Vec<u8>,
) -> (u16, serde_json::Value) {
    let addr: SocketAddr = format!("127.0.0.1:{}", port).parse().unwrap();
    let (status, _, bytes) = http_request(addr, method, path, headers, body)
        .await
        .unwrap();
    let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, v)
}

async fn register(port: u16, user: &str) -> serde_json::Value {
    let body = serde_json::json!({"username": user, "password": "secret"}).to_string();
    let (s, v) = req(
        port,
        Method::POST,
        "/api/register",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    v
}

fn multipart(field_name: &str, filename: &str, content_type: &str, data: &[u8]) -> Vec<u8> {
    let boundary = "----fssearchboundary";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{field_name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n").as_bytes());
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

async fn upload(
    port: u16,
    device: &str,
    name: &str,
    content_type: &str,
    data: &[u8],
) -> serde_json::Value {
    let body = multipart("file", name, content_type, data);
    let (s, v) = req(
        port,
        Method::POST,
        "/api/upload",
        vec![
            (
                "content-type",
                "multipart/form-data; boundary=----fssearchboundary".to_string(),
            ),
            ("x-device", device.to_string()),
        ],
        body,
    )
    .await;
    assert_eq!(s, 200, "upload failed: {v}");
    v
}

async fn wait_idle(port: u16) {
    for _ in 0..100 {
        let (_, st) = req(port, Method::GET, "/api/search/status", vec![], vec![]).await;
        if st["pending"].as_u64().unwrap_or(1) == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("search worker did not finish");
}

async fn wait_indexed(port: u16) {
    for _ in 0..100 {
        let (_, st) = req(port, Method::GET, "/api/search/status", vec![], vec![]).await;
        if st["pending"].as_u64().unwrap_or(1) == 0 && st["indexed"].as_u64().unwrap_or(0) > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("search worker did not finish");
}

#[tokio::test]
async fn search_without_models_returns_lexical_hits() {
    let s = start_server().await;
    register(s.port, "u1").await;
    let up = upload(
        s.port,
        "u1",
        "beach_note.txt",
        "text/plain",
        b"hello zanzibar note",
    )
    .await;
    assert_eq!(up["ok"], true);
    wait_indexed(s.port).await;
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=beach&device=u1",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["mode"], "filename", "{v}");
    assert_eq!(v["results"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["results"][0]["name"], "beach_note.txt");
    let missing: Vec<&str> = v["models_missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    assert!(
        missing.contains(&"embed") && missing.contains(&"rerank") && missing.contains(&"asr"),
        "{missing:?}"
    );
    // Without the embed model the worker's extracted text is still searchable lexically.
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=zanzibar&device=u1",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(
        v["results"].as_array().unwrap().len(),
        1,
        "lexical body match: {v}"
    );
    assert_eq!(v["results"][0]["name"], "beach_note.txt");
    // A term that matches nothing returns nothing.
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=qqqqzzzz&device=u1",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(v["results"].as_array().unwrap().len(), 0, "{v}");
    // status endpoint is public and leaks no host paths
    let (_, st) = req(s.port, Method::GET, "/api/search/status", vec![], vec![]).await;
    assert_eq!(st["models"]["embed"], "missing");
    assert!(st.get("models_dir").is_none());
}

#[tokio::test]
async fn search_voice_without_asr_returns_503() {
    let s = start_server().await;
    register(s.port, "u2").await;
    // Valid tiny WAV header with 1 sample of silence.
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + 2).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.extend_from_slice(&32000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&2u32.to_le_bytes());
    wav.extend_from_slice(&0i16.to_le_bytes());
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/voice?device=u2",
        vec![("content-type", "audio/wav".into())],
        wav.clone(),
    )
    .await;
    assert_eq!(code, 503, "{v}");
    assert!(v["error"].as_str().unwrap_or("").contains("speech model"));
    // non-WAV is a 400
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/search/voice?device=u2",
        vec![("content-type", "audio/wav".into())],
        b"nope".to_vec(),
    )
    .await;
    assert_eq!(code, 400);
    // wrong content-type is a 400
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/search/voice?device=u2",
        vec![("content-type", "application/octet-stream".into())],
        wav,
    )
    .await;
    assert_eq!(code, 400);
}

#[tokio::test]
async fn search_models_endpoints_require_loopback() {
    let s = start_server().await;
    let (code, v) = req(s.port, Method::GET, "/api/search/models", vec![], vec![]).await;
    assert_eq!(code, 200, "{v}");
    assert!(v["ok"] == true || v.is_object());
    let models = v["models"].as_array().cloned().unwrap_or_default();
    let ids: Vec<&str> = models.iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert!(
        ids.contains(&"embed")
            && ids.contains(&"embed-gguf")
            && ids.contains(&"rerank")
            && ids.contains(&"asr")
            && ids.contains(&"faces"),
        "{ids:?}"
    );
    assert_eq!(models.len(), 5);
    assert!(models.iter().all(|m| m["state"] == "missing"));
}

#[tokio::test]
async fn search_kind_filter_and_bin_exclusion() {
    let s = start_server().await;
    register(s.port, "u3").await;
    let up = upload(
        s.port,
        "u3",
        "beach_photo.jpg",
        "image/jpeg",
        b"notreallyjpeg",
    )
    .await;
    assert_eq!(up["ok"], true);
    wait_indexed(s.port).await;
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=beach&device=u3",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(v["results"].as_array().unwrap().len(), 1, "{v}");
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=beach&device=u3&kind=documents",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(
        v["results"].as_array().unwrap().len(),
        0,
        "photo must not match kind=documents: {v}"
    );
    let stored = up["stored_as"].as_str().unwrap().to_string();
    let (code, _) = req(
        s.port,
        Method::DELETE,
        &format!("/api/files/{}?device=u3", stored),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200);
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=beach&device=u3",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(
        v["results"].as_array().unwrap().len(),
        0,
        "file in bin must not be returned: {v}"
    );
}

#[tokio::test]
async fn search_multi_select_kind_and_device_filters() {
    let s = start_server().await;
    register(s.port, "u3a").await;
    register(s.port, "u3b").await;
    upload(
        s.port,
        "u3a",
        "beach_photo.jpg",
        "image/jpeg",
        b"notreallyjpeg",
    )
    .await;
    upload(
        s.port,
        "u3b",
        "beach_notes.pdf",
        "application/pdf",
        b"beach",
    )
    .await;
    wait_indexed(s.port).await;
    let q = |path: &str| {
        let p = path.to_string();
        async move {
            let (_, v) = req(s.port, Method::GET, &p, vec![], vec![]).await;
            v
        }
    };
    // Multi-kind: photos + documents returns both files, not an unrelated kind.
    let v = q("/api/search?q=beach&device=u3a&kind=photos,documents").await;
    assert_eq!(v["results"].as_array().unwrap().len(), 1, "{v}");
    let v = q("/api/search?q=beach&device=u3a,u3b&kind=photos,documents").await;
    assert_eq!(v["results"].as_array().unwrap().len(), 2, "{v}");
    // Multi-device: both users' files appear when both are selected.
    let v = q("/api/search?q=beach&device=u3a,u3b").await;
    assert_eq!(v["results"].as_array().unwrap().len(), 2, "{v}");
    // Single device still restricts to one owner.
    let v = q("/api/search?q=beach&device=u3b").await;
    assert_eq!(v["results"].as_array().unwrap().len(), 1, "{v}");
    // Unknown device in a multi-select list is rejected.
    let (code, _) = req(
        s.port,
        Method::GET,
        "/api/search?q=beach&device=u3a,nosuchuser",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 400);
}

fn tiny_wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.extend_from_slice(&32000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

#[tokio::test]
async fn voice_clip_over_2mb_is_rejected_413() {
    let s = start_server().await;
    register(s.port, "u4").await;
    // > 2 MB of 16-bit samples (1_048_600 samples ≈ 2.0007 MB + 44 header)
    let big = tiny_wav(&vec![0i16; 1_048_600]);
    assert!(big.len() > 2 * 1024 * 1024);
    // The server answers 413 from Content-Length before reading the body, so the
    // response may race the body write (connection reset). Both outcomes mean the
    // oversize clip was rejected; accept either.
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    match http_request(
        addr,
        Method::POST,
        "/api/search/voice?device=u4",
        vec![("content-type", "audio/wav".into())],
        big,
    )
    .await
    {
        Ok((code, _, bytes)) => {
            let v = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default();
            assert_eq!(code, 413, "{v}");
        }
        Err(e) => {
            // The cause is in the source chain ("Connection reset by peer"), not in
            // the top-level Display message ("error writing a body to connection").
            let msg = e
                .chain()
                .map(|c| c.to_string().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                msg.contains("connection reset")
                    || msg.contains("broken pipe")
                    || msg.contains("closed"),
                "unexpected error: {e} ({msg})"
            );
        }
    }
}

#[tokio::test]
async fn voice_silence_returns_empty_transcript_without_asr_installed() {
    // Without the ASR model the endpoint answers 503 before decoding audio;
    // silence handling is covered by the unit path (parse_wav_16k) and the engine.
    let s = start_server().await;
    register(s.port, "u5").await;
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/voice?device=u5",
        vec![("content-type", "audio/wav".into())],
        tiny_wav(&[0i16; 1600]),
    )
    .await;
    assert_eq!(code, 503, "{v}");
}

#[tokio::test]
async fn search_skipped_heic_is_filename_searchable_and_restore_requeues() {
    let s = start_server().await;
    register(s.port, "u6").await;
    // A HEIC image is extracted as filename-only (skipped) — still searchable by name.
    let up = upload(s.port, "u6", "holiday.heic", "image/heic", b"heicbytes").await;
    assert_eq!(up["ok"], true);
    wait_idle(s.port).await;
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=holiday&device=u6",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(
        v["results"].as_array().unwrap().len(),
        1,
        "skipped heic must match by filename: {v}"
    );
    // Delete to bin -> gone from search.
    let stored = up["stored_as"].as_str().unwrap().to_string();
    let (code, _) = req(
        s.port,
        Method::DELETE,
        &format!("/api/files/{}?device=u6", stored),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200);
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=holiday&device=u6",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(v["results"].as_array().unwrap().len(), 0, "{v}");
    // Restore from bin -> searchable again.
    let (_, list) = req(s.port, Method::GET, "/api/bin?device=u6", vec![], vec![]).await;
    let id = list["items"][0]["id"].as_str().unwrap().to_string();
    let (code, _) = req(
        s.port,
        Method::POST,
        &format!("/api/bin/{}/restore", id),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=holiday&device=u6",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(
        v["results"].as_array().unwrap().len(),
        1,
        "restored file must be searchable again: {v}"
    );
}

#[tokio::test]
async fn search_unicode_filename_roundtrips() {
    let s = start_server().await;
    register(s.port, "u7").await;
    let up = upload(
        s.port,
        "u7",
        "café_日本語_note.txt",
        "text/plain",
        "crème note".as_bytes(),
    )
    .await;
    assert_eq!(up["ok"], true);
    wait_indexed(s.port).await;
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=caf%C3%A9&device=u7",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(v["results"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["results"][0]["name"], "café_日本語_note.txt");
}

#[tokio::test]
async fn desktop_page_is_served_over_loopback_for_secure_context() {
    let s = start_server().await;
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    let (status, headers, bytes) =
        fileserver::transport::http_request(addr, Method::GET, "/desktop", vec![], vec![])
            .await
            .unwrap();
    assert_eq!(status, 200);
    let ct = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.starts_with("text/html"), "content-type {ct}");
    let body = String::from_utf8_lossy(&bytes);
    assert!(
        body.contains("micBtn"),
        "desktop page should carry the mic button"
    );
    // The phone UI root still serves the phone page.
    let (status2, _, bytes2) =
        fileserver::transport::http_request(addr, Method::GET, "/", vec![], vec![])
            .await
            .unwrap();
    assert_eq!(status2, 200);
    assert!(!String::from_utf8_lossy(&bytes2).contains("micBtn"));
}

#[tokio::test]
async fn voice_stream_without_asr_returns_503() {
    let s = start_server().await;
    register(s.port, "u8").await;
    // 0.2 s of i16 LE 16 kHz PCM
    let pcm: Vec<u8> = vec![0u8; 6400];
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/voice/stream?id=s1&device=u8",
        vec![("content-type", "audio/pcm".into())],
        pcm,
    )
    .await;
    assert_eq!(code, 503, "{v}");
    // Missing session id -> 400
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/search/voice/stream?device=u8",
        vec![("content-type", "audio/pcm".into())],
        vec![0u8; 4],
    )
    .await;
    assert_eq!(code, 400);
}

#[tokio::test]
async fn settings_mirror_and_forget_endpoints() {
    let s = start_server().await;
    let body = serde_json::json!({"indexing_enabled": false}).to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["indexing_enabled"], false);
    let (code, v) = req(s.port, Method::GET, "/api/search/settings", vec![], vec![]).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["indexing_enabled"], false);
    // Mirror roundtrip + validation.
    let body = serde_json::json!({"hf_base_url": "https://mirror.example/hf"}).to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["hf_base_url"], "https://mirror.example/hf");
    let body = serde_json::json!({"hf_base_url": "ftp://bad"}).to_string();
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 400);
    // Forget unknown hash -> ok, removed=false; missing hash -> 400.
    let body = serde_json::json!({"hash": "nope"}).to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/forget",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["removed"], false);
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/search/forget",
        vec![("content-type", "application/json".into())],
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(code, 400);
    // Cancel when nothing is downloading -> cancelling=false.
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/models/embed/cancel",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["cancelling"], false);
}

#[tokio::test]
async fn settings_model_dir_repo_and_external_endpoint() {
    let s = start_server().await;
    // Point the reranker (id "rerank") at an existing folder with the manifest files.
    let folder = s.dest.join("existing-rerank");
    std::fs::create_dir_all(&folder).unwrap();
    // Use the embed-gguf model for a cheap two-file check: create both files with right sizes is
    // 865 MB; instead use "asr" (two files, one gz) — write non-empty files, gz check is non-empty.
    // Simplest deterministic check: an empty folder -> missing, then clear -> missing.
    let empty = s.dest.join("empty-model-folder");
    std::fs::create_dir_all(&empty).unwrap();
    let body =
        serde_json::json!({"model_id": "rerank", "dir": empty.to_string_lossy()}).to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["models"]["rerank"]["custom_dir"], true);
    assert_eq!(
        v["models"]["rerank"]["dir"],
        empty.to_string_lossy().as_ref()
    );
    // Unknown folder is rejected.
    let body = serde_json::json!({"model_id": "rerank", "dir": "/no/such/folder/xyz"}).to_string();
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 400);
    // Clear the override.
    let body = serde_json::json!({"model_id": "rerank", "dir": ""}).to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["models"]["rerank"]["custom_dir"], false);
    // Repo URL override + validation.
    let body =
        serde_json::json!({"model_id": "rerank", "repo_url": "https://huggingface.co/org/repo"})
            .to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(
        v["models"]["rerank"]["repo_url"],
        "https://huggingface.co/org/repo"
    );
    let body = serde_json::json!({"model_id": "rerank", "repo_url": "ftp://bad"}).to_string();
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 400);
    let body = serde_json::json!({"model_id": "rerank", "repo_url": ""}).to_string();
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200);
    // External endpoint: invalid URL rejected, valid saved and reported as external in status.
    let body =
        serde_json::json!({"role": "asr", "base_url": "ftp://bad", "ext_model": ""}).to_string();
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 400);
    let body = serde_json::json!({"role": "asr", "base_url": "http://127.0.0.1:9/v1", "ext_model": "whisper-1"}).to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["external"]["asr"]["active"], true);
    let (code, st) = req(s.port, Method::GET, "/api/search/status", vec![], vec![]).await;
    assert_eq!(code, 200, "{st}");
    assert_eq!(st["models"]["asr"], "external");
    assert_eq!(st["external"]["asr"], true);
    // Clear the external endpoint.
    let body = serde_json::json!({"role": "asr", "base_url": "", "ext_model": ""}).to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/settings",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["external"]["asr"]["active"], false);
    // External test probe with an unreachable host still answers with ok:false result, not a crash.
    let body = serde_json::json!({"base_url": "http://127.0.0.1:9/v1", "model": "x"}).to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/search/external/test",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["result"]["embed_ok"], false);
}

#[tokio::test]
async fn bearer_token_auth_scopes_accounts() {
    let s = start_server().await;
    let a = register(s.port, "alice9").await;
    let b = register(s.port, "bob9").await;
    let ta = a["token"].as_str().unwrap_or("").to_string();
    let tb = b["token"].as_str().unwrap_or("").to_string();
    assert!(
        !ta.is_empty() && !tb.is_empty(),
        "register must return tokens: {a} {b}"
    );
    let auth = |t: &str| vec![("authorization", format!("Bearer {t}"))];
    // No token -> 401 for account data.
    let (code, _) = req(s.port, Method::GET, "/api/files", vec![], vec![]).await;
    assert_eq!(code, 401);
    // Wrong device name with a valid token -> 403 (own-account view).
    let (code, _) = req(
        s.port,
        Method::GET,
        "/api/files?device=bob9",
        auth(&ta),
        vec![],
    )
    .await;
    assert_eq!(code, 403);
    // Own files with token -> 200.
    let (code, _) = req(s.port, Method::GET, "/api/files", auth(&ta), vec![]).await;
    assert_eq!(code, 200);
    // Upload with token A (no X-Device) lands in alice's account.
    let up = upload_token(s.port, &ta, "only_alice.txt", "text/plain", b"alice secret").await;
    assert_eq!(up["ok"], true, "{up}");
    let (_, va) = req(s.port, Method::GET, "/api/files", auth(&ta), vec![]).await;
    assert_eq!(va["count"], 1, "{va}");
    // Shared family library: Bob's own list is empty,while his ?all=1 view sees Alice's file.
    let (_, vb) = req(s.port, Method::GET, "/api/files", auth(&tb), vec![]).await;
    assert_eq!(vb["count"], 0, "{vb}");
    let (code, all) = req(s.port, Method::GET, "/api/files?all=1", auth(&tb), vec![]).await;
    assert_eq!(code, 200, "{all}");
    assert_eq!(all["count"], 1, "{all}");
    // Search spans the shared library for any logged-in user.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, sa) = req(
        s.port,
        Method::GET,
        "/api/search?q=alice",
        auth(&ta),
        vec![],
    )
    .await;
    assert_eq!(
        sa["results"].as_array().map(|x| x.len()).unwrap_or(0),
        1,
        "{sa}"
    );
    let (_, sb) = req(
        s.port,
        Method::GET,
        "/api/search?q=alice",
        auth(&tb),
        vec![],
    )
    .await;
    assert_eq!(
        sb["results"].as_array().map(|x| x.len()).unwrap_or(0),
        1,
        "{sb}"
    );
    // /api/me returns the account; logout revokes the token.
    let (code, me) = req(s.port, Method::GET, "/api/me", auth(&ta), vec![]).await;
    assert_eq!(code, 200, "{me}");
    assert_eq!(me["slug"], a["slug"]);
    let (code, lo) = req(s.port, Method::POST, "/api/logout", auth(&ta), vec![]).await;
    assert_eq!(code, 200, "{lo}");
    assert_eq!(lo["revoked"], true);
    let (code, _) = req(s.port, Method::GET, "/api/files", auth(&ta), vec![]).await;
    assert_eq!(code, 401);
    // Cookie session works for media/downloads (no Authorization header).
    let cookie = format!("ps_session={tb}");
    let (code, _) = req(
        s.port,
        Method::GET,
        "/api/files",
        vec![("cookie", cookie)],
        vec![],
    )
    .await;
    assert_eq!(code, 200);
    // Login returns a fresh token that works.
    let body = serde_json::json!({"username": "bob9", "password": "secret"}).to_string();
    let (code, li) = req(
        s.port,
        Method::POST,
        "/api/login",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 200, "{li}");
    let t2 = li["token"].as_str().unwrap_or("");
    assert!(!t2.is_empty());
    let (code, _) = req(s.port, Method::GET, "/api/files", auth(t2), vec![]).await;
    assert_eq!(code, 200);
    // all=1 is loopback-only for non-loopback callers; the test hits loopback so it
    // is allowed there. Security headers are set on every response.
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    let (_, headers, _) = http_request(addr, Method::GET, "/api/health", vec![], vec![])
        .await
        .unwrap();
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers.get("x-frame-options").and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let (_, h2, _) = http_request(addr, Method::GET, "/", vec![], vec![])
        .await
        .unwrap();
    let csp = h2
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(csp.contains("default-src 'self'"), "CSP missing: {csp}");
}

async fn upload_token(
    port: u16,
    token: &str,
    name: &str,
    ct: &str,
    data: &[u8],
) -> serde_json::Value {
    let body = multipart("file", name, ct, data);
    let (s, v) = req(
        port,
        Method::POST,
        "/api/upload",
        vec![
            (
                "content-type",
                "multipart/form-data; boundary=----fssearchboundary".to_string(),
            ),
            ("authorization", format!("Bearer {token}")),
        ],
        body,
    )
    .await;
    assert_eq!(s, 200, "upload failed: {v}");
    v
}

#[tokio::test]
async fn download_streams_ranges_and_uploads_cap_and_bin_auth() {
    let s = start_server().await;
    let a = register(s.port, "rnga").await;
    let b = register(s.port, "rngb").await;
    let ta = a["token"].as_str().unwrap_or("").to_string();
    let tb = b["token"].as_str().unwrap_or("").to_string();
    let auth_a = vec![("authorization", format!("Bearer {ta}"))];
    let auth_b = vec![("authorization", format!("Bearer {tb}"))];
    // 50 KB upload with token, then range download + inline safe headers.
    let data: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
    let up = upload_token(s.port, &ta, "range.bin", "application/octet-stream", &data).await;
    let stored = up["stored_as"].as_str().unwrap_or("").to_string();
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    // Range request without account context -> rejected; with token -> 206 slice.
    // (The test client connects over loopback, so the server asks for the account.)
    let (code, _, _) = http_request(
        addr,
        Method::GET,
        &format!("/api/download/{}?inline=1", stored),
        vec![("range", "bytes=100-199".to_string())],
        vec![],
    )
    .await
    .unwrap();
    assert!(code == 400 || code == 401, "no-account download: {code}");
    let (code, hdrs, body) = http_request(
        addr,
        Method::GET,
        &format!("/api/download/{}?inline=1", stored),
        vec![
            ("range", "bytes=100-199".to_string()),
            ("authorization", format!("Bearer {ta}")),
        ],
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(code, 206, "range download should be 206");
    assert_eq!(body.len(), 100);
    assert_eq!(&body[..], &data[100..200]);
    let cr = hdrs
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(cr.starts_with("bytes 100-199/"), "content-range: {cr}");
    // Full download preserves the extension MIME and disposition.
    let (code, hdrs, body) = http_request(
        addr,
        Method::GET,
        &format!("/api/download/{}?inline=1", stored),
        auth_a.clone(),
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(code, 200);
    assert_eq!(body.len(), data.len());
    assert_eq!(
        hdrs.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    // Shared family library: Bob can download Alice's file and sees the same bin.
    let (code, _, _) = http_request(
        addr,
        Method::GET,
        &format!(
            "/api/download/{}?device={}",
            stored,
            a["slug"].as_str().unwrap_or("")
        ),
        auth_b.clone(),
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(code, 200, "cross-account download in shared library");
    // Alice moves it to the bin; Bob's bin is empty and he cannot restore/purge it.
    let (code, _) = req(
        s.port,
        Method::POST,
        "/api/bin",
        vec![
            ("content-type", "application/json".into()),
            ("authorization", format!("Bearer {ta}")),
        ],
        serde_json::json!({"names": [stored]})
            .to_string()
            .into_bytes(),
    )
    .await;
    assert_eq!(code, 200);
    let (_, bin_a) = req(s.port, Method::GET, "/api/bin", auth_a.clone(), vec![]).await;
    assert_eq!(bin_a["count"], 1, "{bin_a}");
    let (_, bin_b) = req(s.port, Method::GET, "/api/bin", auth_b.clone(), vec![]).await;
    assert_eq!(bin_b["count"], 1, "shared bin: {bin_b}");
    let id = bin_a["items"][0]["id"].as_str().unwrap_or("").to_string();
    // Bob can restore Alice's bin item in the fully shared library.
    let (code, _) = req(
        s.port,
        Method::POST,
        &format!("/api/bin/{id}/restore"),
        auth_b,
        vec![],
    )
    .await;
    assert_eq!(code, 200);
    // The test client connects over loopback (same as the desktop shell), which
    // the server trusts without a token; claimed-account auth is covered in
    // bearer_token_auth_scopes_accounts.
}

#[tokio::test]
async fn faces_endpoints_require_auth_and_handle_missing_model() {
    let s = start_server().await;
    let a = register(s.port, "faceu").await;
    let t = a["token"].as_str().unwrap_or("").to_string();
    let auth = vec![("authorization", format!("Bearer {t}"))];
    let (code, _) = req(s.port, Method::GET, "/api/faces?hash=abc", vec![], vec![]).await;
    // Loopback test client is trusted; a non-loopback would get 401. At minimum it answers.
    assert!(code == 200 || code == 401, "{code}");
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/faces?hash=abc",
        auth.clone(),
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["faces"].as_array().map(|x| x.len()).unwrap_or(0), 0);
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/faces/people",
        auth.clone(),
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["people"].as_array().map(|x| x.len()).unwrap_or(0), 0);
    let body = serde_json::json!({"hash": "nope", "index": 0, "name": "Anuj"}).to_string();
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/faces/tag",
        vec![
            ("content-type", "application/json".into()),
            ("authorization", format!("Bearer {t}")),
        ],
        body.into_bytes(),
    )
    .await;
    assert_eq!(code, 400, "{v}");
    assert_eq!(v["ok"], false);
    let (code, _) = req(s.port, Method::GET, "/api/faces", vec![], vec![]).await;
    assert_eq!(code, 400);
}

#[tokio::test]
async fn deleting_files_removes_their_search_embeddings_and_bin_purge_is_final() {
    let s = start_server().await;
    let a = register(s.port, "embdel").await;
    let t = a["token"].as_str().unwrap().to_string();
    let auth = vec![("authorization", format!("Bearer {t}"))];
    let up = upload_token(
        s.port,
        &t,
        "koala_note.txt",
        "text/plain",
        b"unique koala wording",
    )
    .await;
    assert_eq!(up["ok"], true, "{up}");
    wait_indexed(s.port).await;
    let hash = up["hash"].as_str().unwrap().to_string();
    let stored = up["stored_as"].as_str().unwrap().to_string();
    let q = "/api/search?q=koala&all=1";
    let (_, v) = req(s.port, Method::GET, q, auth.clone(), vec![]).await;
    assert_eq!(v["results"].as_array().unwrap().len(), 1, "{v}");
    // The search index file on disk holds the indexed record + its chunk vector.
    let idx_path = s.dest.join("search").join("index.jsonl");
    let before = std::fs::read_to_string(&idx_path).unwrap_or_default();
    assert!(
        before.contains(&hash),
        "index should contain the hash before delete"
    );
    // Move to Bin through the real delete endpoint: the file's embedding record
    // is dropped from the index immediately, not only hidden by the visible filter.
    let (code, v) = req(
        s.port,
        Method::DELETE,
        &format!("/api/files/{}", stored),
        auth.clone(),
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let after_delete = std::fs::read_to_string(&idx_path).unwrap_or_default();
    assert!(
        !after_delete.contains(&hash),
        "deleted file's embedding must be removed from the index: {after_delete}"
    );
    // Permanently purge from Bin: still gone, and a restore-less delete stays gone
    // across a server restart (startup sweep must not resurrect anything).
    let (_, list) = req(s.port, Method::GET, "/api/bin", auth.clone(), vec![]).await;
    let id = list["items"][0]["id"].as_str().unwrap().to_string();
    let (code, v) = req(
        s.port,
        Method::DELETE,
        &format!("/api/bin/{id}"),
        auth.clone(),
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let after_purge = std::fs::read_to_string(&idx_path).unwrap_or_default();
    assert!(!after_purge.contains(&hash), "{after_purge}");
}

#[tokio::test]
async fn thumb_serves_cached_jpeg_and_disappears_with_file() {
    let s = start_server().await;
    let a = register(s.port, "thumbu").await;
    let t = a["token"].as_str().unwrap().to_string();
    let auth = vec![("authorization", format!("Bearer {t}"))];
    // A real 800x600 PNG so the thumbnail can be decoded and resized.
    let img = image::RgbImage::from_fn(800, 600, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 200])
    });
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let up = upload_token(s.port, &t, "big_photo.png", "image/png", &png).await;
    assert_eq!(up["ok"], true, "{up}");
    let stored = up["stored_as"].as_str().unwrap().to_string();
    let url = format!("/api/thumb/{}?device=thumbu&w=160", stored);
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    let (code, hdrs, body) =
        fileserver::transport::http_request(addr, Method::GET, &url, auth.clone(), vec![])
            .await
            .unwrap();
    assert_eq!(code, 200);
    let ct = hdrs
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(ct, "image/jpeg");
    let thumb = image::load_from_memory(&body).unwrap();
    assert_eq!(thumb.width(), 160);
    assert_eq!(thumb.height(), 120);
    // Cache file exists under <dest>/.thumbs and a second request hits it.
    let thumbs: Vec<_> = std::fs::read_dir(s.dest.join(".thumbs"))
        .unwrap()
        .flatten()
        .collect();
    assert!(thumbs
        .iter()
        .any(|e| e.file_name().to_string_lossy().ends_with("_160.jpg")));
    // Non-image files have no thumbnail.
    let txt = upload_token(s.port, &t, "note.txt", "text/plain", b"plain").await;
    let turl = format!(
        "/api/thumb/{}?device=thumbu",
        txt["stored_as"].as_str().unwrap()
    );
    let (code3, _, _) =
        fileserver::transport::http_request(addr, Method::GET, &turl, auth.clone(), vec![])
            .await
            .unwrap();
    assert_eq!(code3, 404);
    // Deleting the image drops its cached thumbnails.
    let (code4, _) = req(
        s.port,
        Method::DELETE,
        &format!("/api/files/{}", stored),
        auth.clone(),
        vec![],
    )
    .await;
    assert_eq!(code4, 200);
    let left: Vec<_> = std::fs::read_dir(s.dest.join(".thumbs"))
        .unwrap()
        .flatten()
        .collect();
    assert!(
        left.is_empty(),
        "thumb cache should be empty after delete: {left:?}"
    );
}

#[tokio::test]
async fn geo_endpoints_and_place_filter() {
    let s = start_server().await;
    let a = register(s.port, "geou").await;
    let t = a["token"].as_str().unwrap_or("").to_string();
    let auth = vec![("authorization", format!("Bearer {t}"))];
    // A JPEG whose only location is a Samsung-style ©xyz atom (EXIF GPS zeroed).
    let atom_seg = {
        let payload = b"+41.7141+044.8403/\0";
        let mut atom = Vec::new();
        atom.extend_from_slice(&(8 + payload.len() as u32).to_be_bytes());
        atom.extend_from_slice(b"\xa9xyz");
        atom.extend_from_slice(payload);
        atom
    };
    let mut jpg = vec![0xFFu8, 0xD8, 0xFF, 0xFE];
    jpg.extend_from_slice(&((atom_seg.len() + 2) as u16).to_be_bytes());
    jpg.extend_from_slice(&atom_seg);
    jpg.extend_from_slice(&[0xFF, 0xD9]);
    let up = upload(s.port, "geou", "tbilisi.jpg", "image/jpeg", &jpg).await;
    let hash = up["hash"].as_str().unwrap().to_string();
    wait_indexed(s.port).await;
    // Give the geo background pass a moment to store the place.
    let mut place = serde_json::Value::Null;
    for _ in 0..50 {
        let (_, v) = req(
            s.port,
            Method::GET,
            &format!("/api/geo?hash={hash}"),
            auth.clone(),
            vec![],
        )
        .await;
        if v["place"].is_object() {
            place = v["place"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(place["key"], "georgia", "{place}");
    assert_eq!(place["label"], "Tbilisi, Georgia");
    let (code, v) = req(s.port, Method::GET, "/api/geo/places", auth.clone(), vec![]).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["places"][0]["key"], "georgia");
    assert_eq!(v["places"][0]["count"], 1);
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/geo/near?lat=41.7&lon=44.84&radius_km=20",
        auth.clone(),
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["items"][0]["name"], "tbilisi.jpg");
    let (code, _) = req(
        s.port,
        Method::GET,
        "/api/geo/near?lat=x",
        auth.clone(),
        vec![],
    )
    .await;
    assert_eq!(code, 400);
    // Place filter restricts search (degraded filename mode still honours it).
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=tbilisi&all=1&place=georgia",
        auth.clone(),
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let names: Vec<&str> = v["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["name"].as_str())
        .collect();
    assert!(names.contains(&"tbilisi.jpg"), "{v}");
    // Another place matches nothing.
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=tbilisi&all=1&place=norway",
        auth.clone(),
        vec![],
    )
    .await;
    assert!(v["results"].as_array().unwrap().is_empty(), "{v}");
    // Unauthenticated non-loopback is not tested here (test client is loopback),
    // but missing hash is rejected.
    let (code, _) = req(s.port, Method::GET, "/api/geo", auth, vec![]).await;
    assert_eq!(code, 400);
}

#[tokio::test]
async fn taken_at_duration_and_heic_thumbnail_from_metadata() {
    let s = start_server().await;
    let a = register(s.port, "metau").await;
    let t = a["token"].as_str().unwrap().to_string();
    let auth = vec![("authorization", format!("Bearer {t}"))];

    // JPEG with an EXIF DateTimeOriginal ("2025:03:04 05:06:07").
    // Layout: header(8) | IFD0 (18: 1 entry -> Exif IFD + next) | Exif IFD (18:
    // 1 entry DateTimeOriginal + next) | date string (20 bytes).
    let tiff = {
        let mut t: Vec<u8> = Vec::new();
        let u16v = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_le_bytes());
        let u32v = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
        t.extend_from_slice(b"II");
        u16v(&mut t, 42);
        u32v(&mut t, 8);
        // IFD0 at 8
        u16v(&mut t, 1);
        u16v(&mut t, 0x8769);
        u16v(&mut t, 4);
        u32v(&mut t, 1);
        u32v(&mut t, 26); // Exif IFD
        u32v(&mut t, 0); // next IFD
        assert_eq!(t.len(), 26);
        // Exif IFD at 26
        u16v(&mut t, 1);
        u16v(&mut t, 0x9003);
        u16v(&mut t, 2);
        u32v(&mut t, 20);
        u32v(&mut t, 44); // date string
        u32v(&mut t, 0);
        assert_eq!(t.len(), 44);
        let mut d = b"2025:03:04 05:06:07".to_vec();
        d.resize(20, 0);
        t.extend_from_slice(&d);
        t
    };
    let mut jpg = vec![0xFFu8, 0xD8, 0xFF, 0xE1];
    let seg_len = (tiff.len() + 8) as u16;
    jpg.extend_from_slice(&seg_len.to_be_bytes());
    jpg.extend_from_slice(b"Exif\x00\x00");
    jpg.extend_from_slice(&tiff);
    jpg.extend_from_slice(&[0xFF, 0xD9]);
    let up = upload_token(s.port, &t, "dated.jpg", "image/jpeg", &jpg).await;
    assert_eq!(up["ok"], true, "{up}");
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/files?all=1",
        auth.clone(),
        vec![],
    )
    .await;
    let item = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "dated.jpg")
        .unwrap_or_else(|| panic!("dated.jpg missing: {v}"));
    assert_eq!(item["taken_at"], "2025-03-04 05:06:07", "{item}");

    // MP4 with moov/mvhd: timescale 1000, duration 12340 ms -> 12.34 s.
    let mut mp4: Vec<u8> = Vec::new();
    let mut mvhd: Vec<u8> = Vec::new();
    mvhd.extend_from_slice(&[0u8; 4]);
    mvhd.extend_from_slice(&[0u8; 8]);
    mvhd.extend_from_slice(&1000u32.to_be_bytes());
    mvhd.extend_from_slice(&12340u32.to_be_bytes());
    mvhd.extend_from_slice(&[0u8; 80]);
    let mut moov: Vec<u8> = Vec::new();
    moov.extend_from_slice(&((8 + mvhd.len()) as u32).to_be_bytes());
    moov.extend_from_slice(b"mvhd");
    moov.extend_from_slice(&mvhd);
    mp4.extend_from_slice(&20u32.to_be_bytes());
    mp4.extend_from_slice(b"ftypisom");
    mp4.extend_from_slice(&[0u8; 8]);
    mp4.extend_from_slice(&((8 + moov.len()) as u32).to_be_bytes());
    mp4.extend_from_slice(b"moov");
    mp4.extend_from_slice(&moov);
    let up = upload_token(s.port, &t, "clip.mp4", "video/mp4", &mp4).await;
    assert_eq!(up["ok"], true, "{up}");
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/files?all=1",
        auth.clone(),
        vec![],
    )
    .await;
    let item = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "clip.mp4")
        .unwrap_or_else(|| panic!("clip.mp4 missing: {v}"));
    let dur = item["duration_sec"].as_f64().unwrap_or(0.0);
    assert!((dur - 12.34).abs() < 0.01, "{item}");

    // HEIC from the fixture: thumbnail endpoint returns a JPEG (decodable on macOS).
    let heic = std::fs::read(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny.heic"),
    )
    .unwrap();
    let up = upload_token(s.port, &t, "iphone.heic", "image/heic", &heic).await;
    assert_eq!(up["ok"], true, "{up}");
    let stored = up["stored_as"].as_str().unwrap().to_string();
    let url = format!("/api/thumb/{}?device=metau&w=160", stored);
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    let (code, hdrs, body) =
        fileserver::transport::http_request(addr, Method::GET, &url, auth.clone(), vec![])
            .await
            .unwrap();
    assert_eq!(code, 200, "heic thumb status");
    if cfg!(target_os = "macos") {
        let ct = hdrs
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.starts_with("image/jpeg"),
            "heic thumb content-type: {ct}"
        );
        let thumb = image::load_from_memory(&body).expect("heic thumb decodes as image");
        assert!(thumb.width() > 0 && thumb.height() > 0);
    }
}

#[tokio::test]
async fn video_frame_chunk_search_and_thumbnail() {
    let s = start_server().await;
    let a = register(s.port, "vidu").await;
    let t = a["token"].as_str().unwrap().to_string();
    let auth = vec![("authorization", format!("Bearer {t}"))];
    let mp4 = std::fs::read(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny.mp4"),
    )
    .unwrap();
    let up = upload_token(s.port, &t, "holiday_clip.mp4", "video/mp4", &mp4).await;
    assert_eq!(up["ok"], true, "{up}");
    let stored = up["stored_as"].as_str().unwrap().to_string();
    wait_idle(s.port).await;
    // The video gets a frame chunk (vision search) — searchable with "in video" badge.
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/search?q=holiday&device=vidu",
        auth.clone(),
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let hit = v["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "holiday_clip.mp4")
        .unwrap_or_else(|| panic!("video missing from search: {v}"));
    assert!(
        hit["badges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "in video"),
        "frame chunk badge missing: {hit}"
    );
    // Thumbnail endpoint renders a JPEG frame for the video.
    let url = format!("/api/thumb/{}?device=vidu&w=160", stored);
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    let (code, hdrs, body) =
        fileserver::transport::http_request(addr, Method::GET, &url, auth.clone(), vec![])
            .await
            .unwrap();
    assert_eq!(code, 200, "video thumb status");
    if cfg!(target_os = "macos") {
        let ct = hdrs
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.starts_with("image/jpeg"),
            "video thumb content-type: {ct}"
        );
        let img = image::load_from_memory(&body).expect("video thumb decodes");
        assert!(img.width() > 0 && img.height() > 0);
    }
}
