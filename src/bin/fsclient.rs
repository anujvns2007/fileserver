//! Native client with transport ladder: QUIC (HTTP/3) → gRPC (h2c) → HTTP multipart.
//!
//! Usage:
//!   fsclient --host 192.168.70.232 [--port 8765] --user rahul --password secret register
//!   fsclient --host 192.168.70.232 [--port 8765] --user rahul --password secret login
//!   fsclient --host ... --user rahul --password secret [--transport auto|quic|grpc|http] upload <file>... [--category camera] [--source DCIM]
//!   fsclient --host ... --user rahul --password secret [--transport auto|quic|grpc|http] list

use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use fileserver::proto::fs as pfs;
use fileserver::store::sha256_hex;
use fileserver::transport::{self, Transport};
use http::Method;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

struct Args {
    host: String,
    port: u16,
    device: String,
    pin: String,
    token: String,
    transport: String,
    category: String,
    source: String,
    command: String,
    files: Vec<String>,
}

fn parse_args() -> Result<Args> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut a = Args {
        host: "127.0.0.1".into(),
        port: 8765,
        device: String::new(),
        pin: String::new(),
        token: std::env::var("FILESERVER_TOKEN").unwrap_or_default(),
        transport: "auto".into(),
        category: "downloads".into(),
        source: "CLI".into(),
        command: String::new(),
        files: Vec::new(),
    };
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--host" => {
                i += 1;
                a.host = raw.get(i).cloned().unwrap_or_default();
            }
            "--port" => {
                i += 1;
                a.port = raw.get(i).and_then(|v| v.parse().ok()).unwrap_or(8765);
            }
            "--device" | "--user" | "--username" => {
                i += 1;
                a.device = raw.get(i).cloned().unwrap_or_default();
            }
            "--pin" | "--password" | "--pass" => {
                i += 1;
                a.pin = raw.get(i).cloned().unwrap_or_default();
            }
            "--token" => {
                i += 1;
                a.token = raw.get(i).cloned().unwrap_or_default();
            }
            "--transport" => {
                i += 1;
                a.transport = raw.get(i).cloned().unwrap_or_else(|| "auto".into());
            }
            "--category" => {
                i += 1;
                a.category = raw.get(i).cloned().unwrap_or_else(|| "downloads".into());
            }
            "--source" => {
                i += 1;
                a.source = raw.get(i).cloned().unwrap_or_else(|| "CLI".into());
            }
            other => {
                if a.command.is_empty() {
                    a.command = other.to_string();
                } else {
                    a.files.push(other.to_string());
                }
            }
        }
        i += 1;
    }
    if a.token.is_empty() && (a.device.is_empty() || a.pin.is_empty()) {
        return Err(anyhow!(
            "required: --user <username> --password <password> (or --token <session-token> / FILESERVER_TOKEN)\nusage: fsclient --host H --port P --user NAME --password PASS [--transport auto|quic|grpc|http] register|login|list|upload <files...>"
        ));
    }
    Ok(a)
}

fn addr_of(a: &Args) -> Result<SocketAddr> {
    format!("{}:{}", a.host, a.port)
        .parse()
        .context("invalid host:port")
}

async fn login(addr: SocketAddr, device: &str, pin: &str) -> Result<String> {
    let body = serde_json::json!({"username": device, "password": pin}).to_string();
    let (status, _, resp) = transport::http_request(
        addr,
        Method::POST,
        "/api/login",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await?;
    let v: serde_json::Value = serde_json::from_slice(&resp).unwrap_or_default();
    if status == 200 && v["ok"] == true {
        println!(
            "logged in as \"{}\" → {}",
            device,
            v["folder"].as_str().unwrap_or("")
        );
        Ok(v["token"].as_str().unwrap_or("").to_string())
    } else {
        Err(anyhow!(
            "login failed ({}): {}",
            status,
            v["message"].as_str().unwrap_or("unknown error")
        ))
    }
}

fn grpc_headers(token: &str) -> Vec<(&'static str, String)> {
    let mut h = vec![
        ("content-type", "application/grpc".into()),
        ("te", "trailers".into()),
    ];
    if !token.is_empty() {
        h.push(("authorization", format!("Bearer {token}")));
    }
    h
}

async fn upload_chunk_via(
    transport_kind: Transport,
    addr: SocketAddr,
    msg: &pfs::UploadChunkRequest,
    token: &str,
) -> Result<pfs::UploadChunkReply> {
    let frame = transport::grpc_frame(msg);
    let path = "/fs.Files/UploadChunk";
    let (body, status_ok) = match transport_kind {
        Transport::Quic => {
            let (status, _, body) = transport::h3_exchange(
                addr,
                "localhost",
                Method::POST,
                path,
                grpc_headers(token),
                frame,
            )
            .await?;
            (body, status == 200)
        }
        Transport::Grpc => {
            let (status, _, body) =
                transport::h2c_request(addr, Method::POST, path, grpc_headers(token), frame)
                    .await?;
            (body, status == 200)
        }
        Transport::Http => return Err(anyhow!("use http_upload for HTTP transport")),
    };
    if !status_ok {
        return Err(anyhow!("non-200 grpc status"));
    }
    let (msg_bytes, grpc_status) = transport::decode_grpc_body(&body)?;
    let reply: pfs::UploadChunkReply = prost::Message::decode(&msg_bytes[..])?;
    if let Some(st) = grpc_status {
        if st != "0" {
            return Ok(reply); // reply.error carries the detail
        }
    }
    Ok(reply)
}

async fn upload_via_grpc(
    transport_kind: Transport,
    addr: SocketAddr,
    a: &Args,
    path: &Path,
    token: &str,
) -> Result<()> {
    let data = tokio::fs::read(path).await?;
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unnamed".into());
    let sha = sha256_hex(&data);
    let upload_id = format!("cli-{}", uuid::Uuid::new_v4());
    let chunk_size = 2 * 1024 * 1024usize;
    let mut offset = 0usize;
    let total = data.len();
    println!(
        "uploading {} ({:.1} KB) via {}",
        name,
        total as f64 / 1024.0,
        transport_kind
    );
    loop {
        let end = (offset + chunk_size).min(total);
        let final_chunk = end == total;
        let msg = pfs::UploadChunkRequest {
            device: a.device.clone(),
            upload_id: upload_id.clone(),
            offset: offset as i64,
            r#final: final_chunk,
            category: a.category.clone(),
            source: a.source.clone(),
            name: name.clone(),
            mime: mime_for(&name),
            sha256: if final_chunk {
                sha.clone()
            } else {
                String::new()
            },
            size: total as i64,
            data: Bytes::copy_from_slice(&data[offset..end]),
        };
        // Retry with resume semantics.
        let mut replied = None;
        for attempt in 1..=10 {
            match upload_chunk_via(transport_kind, addr, &msg, token).await {
                Ok(r) => {
                    replied = Some(r);
                    break;
                }
                Err(e) => {
                    eprintln!("  attempt {} failed: {e}; retrying", attempt);
                    tokio::time::sleep(Duration::from_millis(300 * attempt as u64)).await;
                }
            }
        }
        let r = replied.ok_or_else(|| anyhow!("upload gave up on {}", name))?;
        if !r.ok {
            if r.received > 0 {
                // Server is at a different offset; rewind and continue.
                offset = r.received as usize;
                continue;
            }
            return Err(anyhow!("server rejected chunk: {}", r.error));
        }
        if r.done {
            println!(
                "{} ✓ {}{}",
                name,
                if r.duplicate { "already present " } else { "" },
                r.stored_as
            );
            return Ok(());
        }
        offset = r.received as usize;
        if offset >= total {
            return Err(anyhow!("server reported complete without final flag"));
        }
    }
}

async fn upload_via_http(addr: SocketAddr, a: &Args, path: &Path, token: &str) -> Result<()> {
    let data = tokio::fs::read(path).await?;
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unnamed".into());
    let boundary = format!("----fsclient{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::with_capacity(data.len() + 512);
    for (k, v) in [
        ("category", a.category.as_str()),
        ("source", a.source.as_str()),
        ("size", &data.len().to_string()),
    ] {
        body.extend_from_slice(
            format!(
                "--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n",
                boundary, k, v
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
            boundary, name, mime_for(&name)
        )
        .as_bytes(),
    );
    body.extend_from_slice(&data);
    body.extend_from_slice(format!("\r\n--{}--\r\n", boundary).as_bytes());
    let (status, _, resp) = transport::http_request(
        addr,
        Method::POST,
        "/api/upload",
        vec![
            (
                "content-type",
                format!("multipart/form-data; boundary={}", boundary),
            ),
            ("authorization", format!("Bearer {token}")),
        ],
        body,
    )
    .await?;
    let v: serde_json::Value = serde_json::from_slice(&resp).unwrap_or_default();
    if status == 200 && v["ok"] == true {
        println!(
            "{} ✓ http {}{}",
            name,
            if v["duplicate"] == true {
                "already present "
            } else {
                ""
            },
            v["stored_as"].as_str().unwrap_or("")
        );
        Ok(())
    } else {
        Err(anyhow!(
            "http upload failed ({}): {}",
            status,
            v["error"].as_str().unwrap_or("unknown")
        ))
    }
}

fn mime_for(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "json" => "application/json",
        "mp3" => "audio/mpeg",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
    .to_string()
}

async fn list_via(
    transport_kind: Transport,
    addr: SocketAddr,
    device: &str,
    token: &str,
) -> Result<()> {
    let msg = pfs::ListFilesRequest {
        device: device.to_string(),
    };
    let frame = transport::grpc_frame(&msg);
    let path = "/fs.Files/ListFiles";
    let body = match transport_kind {
        Transport::Quic => {
            transport::h3_exchange(
                addr,
                "localhost",
                Method::POST,
                path,
                grpc_headers(token),
                frame,
            )
            .await?
            .2
        }
        Transport::Grpc => {
            transport::h2c_request(addr, Method::POST, path, grpc_headers(token), frame)
                .await?
                .2
        }
        Transport::Http => {
            let (_, _, body) = transport::http_request(
                addr,
                Method::GET,
                "/api/files",
                vec![("authorization", format!("Bearer {token}"))],
                vec![],
            )
            .await?;
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            for it in v["items"].as_array().cloned().unwrap_or_default() {
                println!(
                    "{}  {}  {}  {}",
                    it["size"].as_i64().unwrap_or(0),
                    it["category"].as_str().unwrap_or(""),
                    it["name"].as_str().unwrap_or(""),
                    it["stored_as"].as_str().unwrap_or("")
                );
            }
            return Ok(());
        }
    };
    let (msg_bytes, _) = transport::decode_grpc_body(&body)?;
    let reply: pfs::ListFilesReply = prost::Message::decode(&msg_bytes[..])?;
    for f in reply.files {
        println!("{}  {}  {}  {}", f.size, f.category, f.name, f.stored_as);
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let a = parse_args()?;
    let addr = addr_of(&a)?;

    let registering = a.command == "register";
    if registering {
        let body = serde_json::json!({"username": a.device, "password": a.pin}).to_string();
        let (status, _, resp) = transport::http_request(
            addr,
            Method::POST,
            "/api/register",
            vec![("content-type", "application/json".into())],
            body.into_bytes(),
        )
        .await?;
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap_or_default();
        if status == 200 && v["ok"] == true {
            println!(
                "registered \"{}\" → {}",
                a.device,
                v["folder"].as_str().unwrap_or("")
            );
            if let Some(t) = v["token"].as_str() {
                println!("session token: {t}");
            }
            return Ok(());
        }
        return Err(anyhow!(
            "register failed ({}): {}",
            status,
            v["message"].as_str().unwrap_or("unknown error")
        ));
    }
    // A session token (--token / FILESERVER_TOKEN) skips the password flow;
    // otherwise log in over HTTP to obtain one.
    let token = if !a.token.is_empty() {
        a.token.clone()
    } else {
        let t = login(addr, &a.device, &a.pin).await?;
        println!("session token: {t}");
        t
    };
    let device = if !a.device.is_empty() {
        a.device.clone()
    } else {
        String::new()
    };

    match a.command.as_str() {
        "login" => Ok(()),
        "list" => {
            let t = match a.transport.as_str() {
                "quic" => Transport::Quic,
                "grpc" => Transport::Grpc,
                "http" => Transport::Http,
                _ => transport::negotiate(addr).await,
            };
            println!("transport: {t}");
            list_via(t, addr, &device, &token).await
        }
        "upload" => {
            if a.files.is_empty() {
                return Err(anyhow!("upload needs at least one file path"));
            }
            let t = match a.transport.as_str() {
                "quic" => Transport::Quic,
                "grpc" => Transport::Grpc,
                "http" => Transport::Http,
                _ => transport::negotiate(addr).await,
            };
            println!("negotiated transport: {t}");
            for f in &a.files {
                let p = Path::new(f);
                if !p.exists() {
                    eprintln!("skip (missing): {}", f);
                    continue;
                }
                match t {
                    Transport::Quic | Transport::Grpc => {
                        upload_via_grpc(t, addr, &a, p, &token).await?
                    }
                    Transport::Http => upload_via_http(addr, &a, p, &token).await?,
                }
            }
            Ok(())
        }
        other => Err(anyhow!(
            "unknown command '{}' (use login | list | upload <files...>)",
            other
        )),
    }
}
