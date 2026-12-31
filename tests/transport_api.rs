//! Integration tests against a live `fileserver` process.
//! Run with: cargo test --test transport_api -- --test-threads=1
//! Requires `fileserver` binary built (cargo build).

use bytes::Bytes;
use http::Method;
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
    }
}

fn free_port() -> u16 {
    let s = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    s.local_addr().unwrap().port()
}

async fn start_server() -> Server {
    let port = free_port();
    let dest = std::env::temp_dir().join(format!("fs-it-{}", port));
    let _ = std::fs::remove_dir_all(&dest);
    let bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/fileserver");
    let child = Command::new(bin)
        .args([
            "--http",
            "--no-search",
            "--port",
            &port.to_string(),
            "--dest",
            dest.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn fileserver");
    // wait for health
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    Server { child, port, dest }
}

/// Register a fresh account (username + password) and return the response.
async fn register(port: u16, user: &str, password: &str) -> serde_json::Value {
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", port).parse().unwrap();
    let body = serde_json::json!({"username": user, "password": password}).to_string();
    let (status, _, bytes) = fileserver::transport::http_request(
        addr,
        Method::POST,
        "/api/register",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(
        status,
        200,
        "register failed: {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

fn upload_msg(
    device: &str,
    upload_id: &str,
    offset: i64,
    final_chunk: bool,
    category: &str,
    source: &str,
    name: &str,
    mime: &str,
    sha: &str,
    size: i64,
    data: &[u8],
) -> fileserver::proto::fs::UploadChunkRequest {
    fileserver::proto::fs::UploadChunkRequest {
        device: device.into(),
        upload_id: upload_id.into(),
        offset,
        r#final: final_chunk,
        category: category.into(),
        source: source.into(),
        name: name.into(),
        mime: mime.into(),
        sha256: sha.into(),
        size,
        data: Bytes::copy_from_slice(data),
    }
}

fn parse_upload_reply(body: &[u8], web: bool) -> fileserver::proto::fs::UploadChunkReply {
    let (msg, _status) = if web {
        fileserver::transport::decode_grpc_body(body).unwrap()
    } else {
        // native grpc: body may not carry trailer frame; just decode first message
        fileserver::transport::decode_grpc_body(body)
            .map(|(m, _)| (m, None))
            .unwrap_or_else(|_| (body.to_vec(), None))
    };
    prost::Message::decode(&msg[..]).unwrap()
}

#[tokio::test]
async fn health_over_http_and_quic() {
    let srv = start_server().await;
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", srv.port).parse().unwrap();
    // HTTP/1.1
    let (status, _, body) =
        fileserver::transport::http_request(addr, Method::GET, "/api/health", vec![], vec![])
            .await
            .unwrap();
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["grpc_web"], true);
    // QUIC / HTTP3
    let (status, _, body) = fileserver::transport::h3_exchange(
        addr,
        "localhost",
        Method::GET,
        "/api/health",
        vec![],
        vec![],
    )
    .await
    .expect("QUIC health failed");
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["ok"], true);
}

#[tokio::test]
async fn grpc_web_chunked_resumable_upload() {
    let srv = start_server().await;
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", srv.port).parse().unwrap();
    register(srv.port, "Chunk Phone", "4321").await;

    let data: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 251) as u8).collect();
    let sha = fileserver::store::sha256_hex(&data);
    let header = vec![("content-type", "application/grpc-web+proto".to_string())];

    // chunk 0: 0..2000
    let m = upload_msg(
        "Chunk Phone",
        "up-1",
        0,
        false,
        "camera",
        "DCIM",
        "C_1.jpg",
        "image/jpeg",
        &sha,
        data.len() as i64,
        &data[..2000],
    );
    let (_, _, body) = fileserver::transport::http_request(
        addr,
        Method::POST,
        "/fs.Files/UploadChunk",
        header.clone(),
        fileserver::transport::grpc_frame(&m),
    )
    .await
    .unwrap();
    let r = parse_upload_reply(&body, true);
    assert!(r.ok);
    assert_eq!(r.received, 2000);

    // Retry same chunk (idempotent) — should report received=2000
    let (_, _, body) = fileserver::transport::http_request(
        addr,
        Method::POST,
        "/fs.Files/UploadChunk",
        header.clone(),
        fileserver::transport::grpc_frame(&m),
    )
    .await
    .unwrap();
    let r = parse_upload_reply(&body, true);
    assert!(r.ok);
    assert_eq!(r.received, 2000);

    // Simulate a gap (offset ahead) — server says rewind
    let gap = upload_msg(
        "Chunk Phone",
        "up-1",
        3000,
        false,
        "camera",
        "DCIM",
        "C_1.jpg",
        "image/jpeg",
        &sha,
        data.len() as i64,
        &data[3000..3500],
    );
    let (_, _, body) = fileserver::transport::http_request(
        addr,
        Method::POST,
        "/fs.Files/UploadChunk",
        header.clone(),
        fileserver::transport::grpc_frame(&gap),
    )
    .await
    .unwrap();
    let r = parse_upload_reply(&body, true);
    assert!(!r.ok);
    assert_eq!(r.received, 2000);

    // Resume from acknowledged offset 2000 and finish
    let rest = upload_msg(
        "Chunk Phone",
        "up-1",
        2000,
        true,
        "camera",
        "DCIM",
        "C_1.jpg",
        "image/jpeg",
        &sha,
        data.len() as i64,
        &data[2000..],
    );
    let (_, _, body) = fileserver::transport::http_request(
        addr,
        Method::POST,
        "/fs.Files/UploadChunk",
        header.clone(),
        fileserver::transport::grpc_frame(&rest),
    )
    .await
    .unwrap();
    let r = parse_upload_reply(&body, true);
    assert!(r.ok && r.done);
    assert_eq!(r.hash, sha);
    assert_eq!(r.received, 5000);

    // File on disk matches exactly
    let stored = srv
        .dest
        .join("devices/chunk-phone/files")
        .join(&r.stored_as);
    assert_eq!(std::fs::read(&stored).unwrap(), data);

    // Duplicate re-upload is skipped
    let dup = upload_msg(
        "Chunk Phone",
        "up-2",
        0,
        true,
        "camera",
        "DCIM",
        "C_1_again.jpg",
        "image/jpeg",
        &sha,
        data.len() as i64,
        &data,
    );
    let (_, _, body) = fileserver::transport::http_request(
        addr,
        Method::POST,
        "/fs.Files/UploadChunk",
        header,
        fileserver::transport::grpc_frame(&dup),
    )
    .await
    .unwrap();
    let r = parse_upload_reply(&body, true);
    assert!(r.ok && r.done && r.duplicate);
}

#[tokio::test]
async fn grpc_native_h2c_and_quic_upload() {
    let srv = start_server().await;
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", srv.port).parse().unwrap();
    register(srv.port, "Native Box", "7777").await;
    let data = b"native grpc upload payload".to_vec();
    let sha = fileserver::store::sha256_hex(&data);

    // h2c gRPC (native)
    let m = upload_msg(
        "Native Box",
        "h2c-1",
        0,
        true,
        "documents",
        "Docs",
        "doc.pdf",
        "application/pdf",
        &sha,
        data.len() as i64,
        &data,
    );
    let (status, headers, body) = fileserver::transport::h2c_request(
        addr,
        Method::POST,
        "/fs.Files/UploadChunk",
        vec![
            ("content-type", "application/grpc".to_string()),
            ("te", "trailers".to_string()),
        ],
        fileserver::transport::grpc_frame(&m),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "h2c status");
    let _ = headers;
    // Native gRPC over h2 may put grpc-status in trailers; our hyper test collects body only.
    // Decode the first frame.
    let (msg, _st) = fileserver::transport::decode_grpc_body(&body).unwrap();
    let r: fileserver::proto::fs::UploadChunkReply = prost::Message::decode(&msg[..]).unwrap();
    assert!(r.ok && r.done, "h2c upload reply: {:?}", r);

    // QUIC HTTP/3 gRPC
    let m = upload_msg(
        "Native Box",
        "h3-1",
        0,
        true,
        "documents",
        "Docs",
        "doc2.pdf",
        "application/pdf",
        &sha,
        data.len() as i64,
        &data,
    );
    let (status, _, body) = fileserver::transport::h3_exchange(
        addr,
        "localhost",
        Method::POST,
        "/fs.Files/UploadChunk",
        vec![
            ("content-type", "application/grpc".to_string()),
            ("te", "trailers".to_string()),
        ],
        fileserver::transport::grpc_frame(&m),
    )
    .await
    .expect("QUIC gRPC upload failed");
    assert_eq!(status, 200);
    let (msg, _st) = fileserver::transport::decode_grpc_body(&body).unwrap();
    let r: fileserver::proto::fs::UploadChunkReply = prost::Message::decode(&msg[..]).unwrap();
    assert!(r.ok && r.done && r.duplicate, "h3 upload reply: {:?}", r);
}

#[tokio::test]
async fn multipart_upload_and_device_isolation() {
    let srv = start_server().await;
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", srv.port).parse().unwrap();
    register(srv.port, "Dev A", "1111").await;
    register(srv.port, "Dev B", "2222").await;

    let boundary = "----testboundary123";
    let file_bytes = b"multipart file content";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"category\"\r\n\r\ncamera\r\n");
    body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"file\"; filename=\"m_1.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n");
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(format!("\r\n--{}--\r\n", boundary).as_bytes());

    let (status, _, resp) = fileserver::transport::http_request(
        addr,
        Method::POST,
        "/api/upload",
        vec![
            (
                "content-type",
                format!("multipart/form-data; boundary={}", boundary),
            ),
            ("x-device", "Dev A".to_string()),
        ],
        body,
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&resp));
    let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["size"], file_bytes.len());

    // Dev B list is empty
    let (_, _, resp_b) = fileserver::transport::http_request(
        addr,
        Method::GET,
        "/api/files",
        vec![("x-device", "Dev B".to_string())],
        vec![],
    )
    .await
    .unwrap();
    let vb: serde_json::Value = serde_json::from_slice(&resp_b).unwrap();
    assert_eq!(vb["count"], 0);
}

#[tokio::test]
async fn parallel_uploads_through_dropping_proxy() {
    // Start a TCP proxy that kills the client connection after 3 requests to force retries.
    let srv = start_server().await;
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", srv.port).parse().unwrap();
    register(srv.port, "Drop Phone", "5555").await;

    let proxy_port = free_port();
    let upstream = addr;
    let proxy = tokio::spawn(async move {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", proxy_port))
            .await
            .unwrap();
        let mut connections = 0;
        loop {
            let (client, _) = match listener.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            connections += 1;
            // Drop every 2nd connection immediately after accept to simulate disconnects.
            if connections % 2 == 0 {
                drop(client);
                continue;
            }
            let up = match tokio::net::TcpStream::connect(upstream).await {
                Ok(u) => u,
                Err(_) => continue,
            };
            let (mut cr, mut cw) = client.into_split();
            let (mut ur, mut uw) = up.into_split();
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut cr, &mut uw).await;
            });
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut ur, &mut cw).await;
            });
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Upload 3 files in parallel directly against the proxy with retries, using gRPC-Web.
    let proxy_addr: std::net::SocketAddr = format!("127.0.0.1:{}", proxy_port).parse().unwrap();
    let files: Vec<(String, Vec<u8>)> = (0..3)
        .map(|i| {
            let name = format!("parallel_{}.bin", i);
            let data: Vec<u8> = (0..3000u32).map(|j| ((j * (i + 3)) % 253) as u8).collect();
            (name, data)
        })
        .collect();

    let mut tasks = Vec::new();
    for (idx, (name, data)) in files.clone().into_iter().enumerate() {
        let addr = proxy_addr;
        let name = name.clone();
        tasks.push(tokio::spawn(async move {
            let sha = fileserver::store::sha256_hex(&data);
            let header = vec![("content-type", "application/grpc-web+proto".to_string())];
            let mut offset = 0usize;
            let chunk = 1024usize;
            let mut upload_id = format!("par-{}-{}", idx, uuid::Uuid::new_v4());
            let mut attempts = 0;
            while offset < data.len() {
                let end = (offset + chunk).min(data.len());
                let final_chunk = end == data.len();
                let m = upload_msg(
                    "Drop Phone",
                    &upload_id,
                    offset as i64,
                    final_chunk,
                    "downloads",
                    "DL",
                    &name,
                    "application/octet-stream",
                    &sha,
                    data.len() as i64,
                    &data[offset..end],
                );
                let frame = fileserver::transport::grpc_frame(&m);
                let mut progressed = false;
                for _ in 0..60 {
                    attempts += 1;
                    match fileserver::transport::http_request(
                        addr,
                        Method::POST,
                        "/fs.Files/UploadChunk",
                        header.clone(),
                        frame.clone(),
                    )
                    .await
                    {
                        Err(_) => {
                            // Connection dropped: retry the SAME chunk on the SAME session.
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        Ok((_, _, body)) => match parse_upload_reply_checked(&body) {
                            Err(_) => {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                            Ok(r) if r.ok => {
                                if r.done {
                                    assert_eq!(r.hash, sha, "hash mismatch for {}", name);
                                    offset = data.len();
                                } else {
                                    offset = r.received as usize;
                                }
                                progressed = true;
                                break;
                            }
                            Ok(r) => {
                                if r.received > 0 {
                                    // Rewind to the server's acknowledged offset.
                                    offset = r.received as usize;
                                } else {
                                    // Session vanished: start a new one from zero.
                                    upload_id = format!("par-{}-{}", idx, uuid::Uuid::new_v4());
                                    offset = 0;
                                }
                                progressed = true;
                                break;
                            }
                        },
                    }
                }
                assert!(progressed, "upload stuck for {} at offset {}", name, offset);
            }
            attempts
        }));
    }
    for t in tasks {
        let _ = t.await.unwrap();
    }
    proxy.abort();

    // Verify all three landed with correct bytes.
    let files_dir = srv.dest.join("devices/drop-phone/files");
    let entries: Vec<_> = std::fs::read_dir(&files_dir).unwrap().flatten().collect();
    assert_eq!(
        entries.len(),
        3,
        "expected 3 files, got {:?}",
        entries.iter().map(|e| e.file_name()).collect::<Vec<_>>()
    );
    for (name, data) in files {
        let sha = fileserver::store::sha256_hex(&data);
        let found = entries.iter().any(|e| {
            e.file_name().to_string_lossy().contains(&name)
                && std::fs::read(e.path()).unwrap() == data
        });
        assert!(found, "missing or corrupt {}", name);
        let _ = sha;
    }
}

fn parse_upload_reply_checked(
    body: &[u8],
) -> Result<fileserver::proto::fs::UploadChunkReply, anyhow::Error> {
    let (msg, _status) = fileserver::transport::decode_grpc_body(body)?;
    let r: fileserver::proto::fs::UploadChunkReply = prost::Message::decode(&msg[..])?;
    Ok(r)
}
