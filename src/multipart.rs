//! Streaming multipart/form-data parser: never holds a whole file in memory.
//! File parts are streamed to a temp file while SHA-256 is computed.

use bytes::Bytes;
use futures_util::StreamExt;
use salvo::http::Request;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io;
use std::io::Write;
use std::path::PathBuf;

pub const MAX_FIELD_BYTES: usize = 64 * 1024;

pub struct UploadedPart {
    pub tmp_path: PathBuf,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
    pub sha256: String,
}

pub struct MultipartResult {
    pub fields: HashMap<String, String>,
    pub file: Option<UploadedPart>,
}

fn find_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("boundary=") {
            return Some(rest.trim_matches('"').to_string());
        }
    }
    None
}

fn parse_disposition(disposition: &str) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut filename = None;
    for part in disposition.split(';').skip(1) {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("name=") {
            name = Some(v.trim_matches('"').to_string());
        } else if let Some(v) = part.strip_prefix("filename=") {
            filename = Some(v.trim_matches('"').to_string());
        }
    }
    (name, filename)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

struct BodyReader {
    body: salvo::http::ReqBody,
    buf: Vec<u8>,
    eof: bool,
}

impl BodyReader {
    fn new(body: salvo::http::ReqBody) -> Self {
        Self {
            body,
            buf: Vec::with_capacity(64 * 1024),
            eof: false,
        }
    }

    /// Pull more bytes into `buf`. Returns false at EOF.
    async fn more(&mut self) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        loop {
            match self.body.next().await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        let bytes: Bytes = data;
                        self.buf.extend_from_slice(&bytes);
                        return Ok(true);
                    } // ignore trailer frames
                }
                Some(Err(e)) => return Err(io::Error::other(e.to_string())),
                None => {
                    self.eof = true;
                    return Ok(false);
                }
            }
        }
    }

    /// Read until `needle`, returning bytes before it; consumes needle and CRLF.
    /// Returns false if the closing `--` boundary was reached.
    async fn read_until_boundary(
        &mut self,
        marker: &[u8],
        mut sink: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<bool> {
        let keep = marker.len().saturating_sub(1);
        loop {
            if let Some(i) = find_subslice(&self.buf, marker) {
                if i > 0 {
                    sink(&self.buf[..i])?;
                }
                self.buf.drain(..i + marker.len());
                while self.buf.len() < 2 {
                    if !self.more().await? {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "truncated multipart boundary",
                        ));
                    }
                }
                if self.buf.starts_with(b"--") {
                    self.buf.drain(..2);
                    return Ok(false);
                }
                if self.buf.starts_with(b"\r\n") {
                    self.buf.drain(..2);
                    return Ok(true);
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "malformed multipart boundary",
                ));
            }
            if self.buf.len() > keep {
                let n = self.buf.len() - keep;
                sink(&self.buf[..n])?;
                self.buf.drain(..n);
            }
            if !self.more().await? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated multipart body",
                ));
            }
        }
    }
}

fn parse_headers(raw: &[u8]) -> HashMap<String, String> {
    let text = String::from_utf8_lossy(raw);
    let mut map = HashMap::new();
    for line in text.split("\r\n") {
        if let Some((k, v)) = line.split_once(':') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    map
}

/// Stream a multipart body from `req`. `make_tmp` creates a unique path for the file part.
pub async fn parse_streaming(
    req: &mut Request,
    make_tmp: impl FnOnce() -> PathBuf,
    max_file_bytes: u64,
) -> io::Result<MultipartResult> {
    let content_type = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let boundary = find_boundary(&content_type)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing multipart boundary"))?;
    let first_marker = format!("--{}", boundary).into_bytes();
    let marker = format!("\r\n--{}", boundary).into_bytes();

    let mut reader = BodyReader::new(req.take_body());

    // Skip to first boundary.
    loop {
        if reader.buf.starts_with(&first_marker) {
            reader.buf.drain(..first_marker.len());
            while reader.buf.len() < 2 {
                if !reader.more().await? {
                    break;
                }
            }
            if reader.buf.starts_with(b"--") {
                return Ok(MultipartResult {
                    fields: HashMap::new(),
                    file: None,
                });
            }
            if reader.buf.starts_with(b"\r\n") {
                reader.buf.drain(..2);
                break;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed multipart start",
            ));
        }
        if reader.buf.len() > first_marker.len() + 4 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed multipart start",
            ));
        }
        if !reader.more().await? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty multipart body",
            ));
        }
    }

    let mut fields = HashMap::new();
    let mut file: Option<UploadedPart> = None;
    let mut make_tmp = Some(make_tmp);

    loop {
        // Read part headers up to CRLFCRLF.
        let header_end = loop {
            if let Some(pos) = find_subslice(&reader.buf, b"\r\n\r\n") {
                break pos;
            }
            if reader.buf.len() > 32 * 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "multipart header too large",
                ));
            }
            if !reader.more().await? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated multipart headers",
                ));
            }
        };
        let headers_bytes: Vec<u8> = reader.buf.drain(..header_end + 4).collect();
        let headers = parse_headers(&headers_bytes);
        let disposition = headers
            .get("content-disposition")
            .cloned()
            .unwrap_or_default();
        let (field_name, filename) = parse_disposition(&disposition);

        if let Some(fname) = filename {
            let tmp = make_tmp
                .take()
                .map(|f| f())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "multiple file parts"))?;
            let mut fh = std::fs::File::create(&tmp)?;
            let mut hasher = Sha256::new();
            let mut size: u64 = 0;
            let more = reader
                .read_until_boundary(&marker, |chunk| {
                    if size + chunk.len() as u64 > max_file_bytes {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
                    }
                    fh.write_all(chunk)?;
                    hasher.update(chunk);
                    size += chunk.len() as u64;
                    Ok(())
                })
                .await;
            drop(fh);
            if more.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            let more = more?;
            let sha = hasher.finalize();
            file = Some(UploadedPart {
                tmp_path: tmp,
                filename: fname,
                content_type: headers
                    .get("content-type")
                    .cloned()
                    .unwrap_or_else(|| "application/octet-stream".to_string()),
                size,
                sha256: crate::store::hex(&sha),
            });
            if !more {
                break;
            }
        } else {
            let mut value: Vec<u8> = Vec::new();
            let more = reader
                .read_until_boundary(&marker, |chunk| {
                    if value.len() + chunk.len() > MAX_FIELD_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "form field too large",
                        ));
                    }
                    value.extend_from_slice(chunk);
                    Ok(())
                })
                .await?;
            if let Some(n) = field_name {
                fields.insert(n, String::from_utf8_lossy(&value).to_string());
            }
            if !more {
                break;
            }
        }
    }

    Ok(MultipartResult { fields, file })
}
