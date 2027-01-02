//! External inference backends (OpenAI-compatible HTTP API).
//!
//! One base URL serves the three roles:
//!   embed  -> POST {base}/embeddings          {"model", "input": [text, …]} -> data[].embedding
//!   rerank -> POST {base}/rerank              {"model", "query", "documents": [...]} -> results[].relevance_score
//!             (fallback: {base}/score with {"text_1": query, "text_2": [...]}; plain embed similarity if absent)
//!   asr    -> POST {base}/audio/transcriptions multipart file=WAV, model -> {"text"}

use super::audio;
use super::Fail;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

pub const EXTERNAL_MODEL_ID: &str = "openai";

pub struct ExternalClient {
    base: String,
    api_key: String,
    client: reqwest::blocking::Client,
}

impl ExternalClient {
    /// `api_key` (optional) is sent as `Authorization: Bearer` for servers that
    /// require it; empty for unauthenticated local servers.
    pub fn new(base: &str, api_key: &str) -> Result<Self, Fail> {
        let base = base.trim().trim_end_matches('/').to_string();
        if !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(Fail::Decode(
                "external URL must start with http:// or https://".into(),
            ));
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| Fail::Decode(format!("external client: {e}")))?;
        Ok(ExternalClient {
            base,
            api_key: api_key.trim().to_string(),
            client,
        })
    }

    fn with_auth(
        &self,
        rb: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        if self.api_key.is_empty() {
            rb
        } else {
            rb.header("authorization", format!("Bearer {}", self.api_key))
        }
    }

    fn post_json(&self, path: &str, body: &Value) -> Result<Value, Fail> {
        let url = format!("{}{}", self.base, path);
        let resp = self
            .with_auth(
                self.client
                    .post(&url)
                    .header("content-type", "application/json"),
            )
            .body(body.to_string())
            .send()
            .map_err(|e| Fail::Decode(format!("external {url}: {e}")))?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            let short: String = text.chars().take(200).collect();
            return Err(Fail::Decode(format!(
                "external {path} -> HTTP {status}: {short}"
            )));
        }
        serde_json::from_str(&text).map_err(|e| Fail::Decode(format!("external {path} json: {e}")))
    }

    /// `{base}/embeddings` with a raw `input` value (e.g. a multimodal content
    /// part list). Returns the first embedding.
    pub fn embed_raw_input(&self, model: &str, input: Value) -> Result<Vec<f32>, Fail> {
        let body = json!({"model": model, "input": input});
        let v = self.post_json("/embeddings", &body)?;
        let emb = v
            .get("data")
            .and_then(|d| d.get(0))
            .and_then(|d| d.get("embedding"))
            .and_then(|e| e.as_array())
            .ok_or_else(|| Fail::Decode("external /embeddings: missing embedding".into()))?;
        let vec: Vec<f32> = emb
            .iter()
            .filter_map(|x| x.as_f64())
            .map(|x| x as f32)
            .collect();
        if vec.is_empty() {
            return Err(Fail::Decode("external /embeddings: empty vector".into()));
        }
        Ok(vec)
    }

    /// `{base}/embeddings` for a batch of texts. Vectors are returned as-is
    /// (normalized by the caller where needed).
    pub fn embed_texts(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>, Fail> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let body = json!({"model": model, "input": inputs});
        let v = self.post_json("/embeddings", &body)?;
        let data = v
            .get("data")
            .and_then(|d| d.as_array())
            .ok_or_else(|| Fail::Decode("external /embeddings: missing data".into()))?;
        let mut out: Vec<(usize, Vec<f32>)> = Vec::with_capacity(data.len());
        for (i, item) in data.iter().enumerate() {
            let idx = item
                .get("index")
                .and_then(|x| x.as_u64())
                .map(|x| x as usize)
                .unwrap_or(i);
            let emb = item
                .get("embedding")
                .and_then(|e| e.as_array())
                .ok_or_else(|| Fail::Decode("external /embeddings: missing embedding".into()))?;
            let vec: Vec<f32> = emb
                .iter()
                .filter_map(|x| x.as_f64())
                .map(|x| x as f32)
                .collect();
            if vec.is_empty() {
                return Err(Fail::Decode("external /embeddings: empty vector".into()));
            }
            out.push((idx, vec));
        }
        out.sort_by_key(|(i, _)| *i);
        let vecs: Vec<Vec<f32>> = out.into_iter().map(|(_, v)| v).collect();
        if vecs.len() != inputs.len() {
            return Err(Fail::Decode(format!(
                "external /embeddings returned {} vectors for {} inputs",
                vecs.len(),
                inputs.len()
            )));
        }
        Ok(vecs)
    }

    /// Rerank `passages` for `query` with an OpenAI-compatible rerank endpoint.
    /// Tries `/rerank`, then `/score` (Hugging Face TEI style), then cosine of
    /// `/embeddings` as a last resort so any OpenAI-compatible server works.
    pub fn rerank(&self, model: &str, query: &str, passages: &[String]) -> Result<Vec<f32>, Fail> {
        if passages.is_empty() {
            return Ok(Vec::new());
        }
        // 1) /rerank  {"model", "query", "documents": [...]} -> results[{index, relevance_score}]
        let body =
            json!({"model": model, "query": query, "documents": passages, "top_n": passages.len()});
        if let Ok(v) = self.post_json("/rerank", &body) {
            if let Some(results) = v.get("results").and_then(|r| r.as_array()) {
                let mut out = vec![0f32; passages.len()];
                let mut seen = 0;
                for item in results {
                    let idx = item
                        .get("index")
                        .and_then(|x| x.as_u64())
                        .map(|x| x as usize);
                    let score = item
                        .get("relevance_score")
                        .or_else(|| item.get("score"))
                        .and_then(|x| x.as_f64());
                    if let (Some(i), Some(s)) = (idx, score) {
                        if i < out.len() {
                            out[i] = s as f32;
                            seen += 1;
                        }
                    }
                }
                if seen == passages.len() {
                    return Ok(out);
                }
            }
        }
        // 2) /score {"model", "text_1": query, "text_2": [...]} -> [{index, score}]
        let body = json!({"model": model, "text_1": query, "text_2": passages});
        if let Ok(v) = self.post_json("/score", &body) {
            let scores: Option<Vec<f32>> = v.as_array().and_then(|arr| {
                let mut out = vec![f32::NAN; passages.len()];
                for item in arr {
                    let idx = item
                        .get("index")
                        .and_then(|x| x.as_u64())
                        .map(|x| x as usize);
                    let score = item.get("score").and_then(|x| x.as_f64());
                    if let (Some(i), Some(s)) = (idx, score) {
                        if i < out.len() {
                            out[i] = s as f32;
                        }
                    }
                }
                if out.iter().all(|s| !s.is_nan()) {
                    Some(out)
                } else {
                    None
                }
            });
            if let Some(scores) = scores {
                return Ok(scores);
            }
        }
        // 3) Embedding cosine similarity (no rerank endpoint present).
        let mut inputs = Vec::with_capacity(passages.len() + 1);
        inputs.push(query.to_string());
        inputs.extend(passages.iter().cloned());
        let vecs = self.embed_texts(model, &inputs)?;
        let q = &vecs[0];
        Ok(vecs[1..].iter().map(|v| cos(q, v)).collect())
    }

    /// `{base}/audio/transcriptions` for 16 kHz mono f32 PCM; returns the text.
    pub fn transcribe(&self, model: &str, pcm: &[f32]) -> Result<String, Fail> {
        let wav = audio::encode_wav_16k(pcm);
        let url = format!("{}/audio/transcriptions", self.base);
        // Hand-built multipart body (avoids the reqwest multipart feature).
        const BOUNDARY: &str = "----photosyncvoiceboundary";
        let mut body: Vec<u8> = Vec::with_capacity(wav.len() + 256);
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&wav);
        body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
        let resp = self
            .with_auth(
                self.client
                    .post(&url)
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={BOUNDARY}"),
                    )
                    .timeout(Duration::from_secs(300)),
            )
            .body(body)
            .send()
            .map_err(|e| Fail::Decode(format!("external {url}: {e}")))?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            let short: String = text.chars().take(200).collect();
            return Err(Fail::Decode(format!(
                "external /audio/transcriptions -> HTTP {status}: {short}"
            )));
        }
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| Fail::Decode(format!("external asr json: {e}")))?;
        Ok(v.get("text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim()
            .to_string())
    }
}

fn cos(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na > 0.0 && nb > 0.0 {
        dot / (na * nb)
    } else {
        0.0
    }
}

/// Resample an arbitrary-rate mono f32 recording to 16 kHz (external ASR
/// endpoints expect 16 kHz WAV).
pub fn resample_16k(samples: &[f32], from_rate: u32) -> Vec<f32> {
    if from_rate == 0 || from_rate == audio::VOICE_SAMPLE_RATE || samples.is_empty() {
        return samples.to_vec();
    }
    let ratio = audio::VOICE_SAMPLE_RATE as f64 / from_rate as f64;
    let out_len = ((samples.len() as f64) * ratio).round() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 / ratio;
        let j = pos.floor() as usize;
        let frac = (pos - j as f64) as f32;
        let a = samples.get(j).copied().unwrap_or(0.0);
        let b = samples.get(j + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

/// Probe `{base}/models` (optional; returns false on any failure).
pub fn ping(base: &str, api_key: &str) -> bool {
    let Ok(c) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(4))
        .connect_timeout(Duration::from_secs(2))
        .build()
    else {
        return false;
    };
    let url = format!("{}/models", base.trim().trim_end_matches('/'));
    let mut rb = c.get(&url);
    if !api_key.trim().is_empty() {
        rb = rb.header("authorization", format!("Bearer {}", api_key.trim()));
    }
    rb.send().map(|r| r.status().is_success()).unwrap_or(false)
}

/// Read a local image as a data URL for multimodal embedding endpoints.
/// Used by `Embedder::embed_image` when the external embedder is an
/// OpenAI-compatible multimodal model (text-only endpoints get the title).
pub fn image_data_url(path: &Path) -> Option<String> {
    use base64::Engine;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(ext.as_str(), "heic" | "heif") {
        // OpenAI-compatible endpoints do not take HEIC: send a JPEG re-encode.
        let (rgba, orientation) = crate::media::decode_image(path).ok()?;
        let mut img = image::DynamicImage::ImageRgba8(rgba);
        img.apply_orientation(orientation);
        let mut jpg = Vec::new();
        img.write_to(
            &mut std::io::Cursor::new(&mut jpg),
            image::ImageFormat::Jpeg,
        )
        .ok()?;
        return Some(format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&jpg)
        ));
    }
    let bytes = std::fs::read(path).ok()?;
    let mime = match ext.as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/jpeg",
    };
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_16k_scales_length_and_preserves_signal() {
        let n = 8000; // 1 s at 8 kHz
        let s: Vec<f32> = (0..n).map(|i| (i as f32 * 0.01).sin()).collect();
        let out = resample_16k(&s, 8000);
        assert_eq!(out.len(), 16000);
        assert!((out[0] - s[0]).abs() < 1e-4);
        // same rate is identity
        assert_eq!(resample_16k(&s, 16000), s);
        assert!(resample_16k(&[], 8000).is_empty());
    }

    #[test]
    fn cos_is_scale_invariant_and_handles_empty() {
        assert!((cos(&[1.0, 0.0], &[2.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!((cos(&[1.0, 0.0], &[0.0, 1.0])).abs() < 1e-6);
        assert_eq!(cos(&[], &[]), 0.0);
        assert_eq!(cos(&[1.0], &[1.0, 2.0]), 0.0);
    }

    /// Minimal HTTP stub: answers each connection with the provided handler body.
    fn stub_server(
        handler: impl Fn(&str, &[u8]) -> (u16, String, Vec<u8>) + Send + Sync + 'static,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = std::sync::Arc::new(handler);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { break };
                let h = std::sync::Arc::clone(&handler);
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    // read headers
                    let mut head_end = None;
                    loop {
                        let n = sock.read(&mut tmp).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            head_end = Some(pos + 4);
                            break;
                        }
                    }
                    let Some(he) = head_end else { return };
                    let head = String::from_utf8_lossy(&buf[..he]).to_string();
                    let cl: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            if k.eq_ignore_ascii_case("content-length") {
                                v.trim().parse().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    while buf.len() < he + cl {
                        let n = sock.read(&mut tmp).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = &buf[he..buf.len().min(he + cl)];
                    let (status, ctype, resp) = h(&head, body);
                    let hdr = format!(
                        "HTTP/1.1 {status} OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        resp.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes());
                    let _ = sock.write_all(&resp);
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn openai_compatible_embed_rerank_asr_roundtrip() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static HITS: AtomicUsize = AtomicUsize::new(0);
        let (base, _h) = stub_server(|head, body| {
            let first = head.lines().next().unwrap_or("").to_string();
            if first.contains("/embeddings") {
                HITS.fetch_add(1, Ordering::SeqCst);
                let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
                let n = v
                    .get("input")
                    .and_then(|i| i.as_array())
                    .map(|a| a.len())
                    .unwrap_or(1);
                let data: Vec<Value> = (0..n)
                    .map(|i| json!({"index": i, "embedding": [1.0, 0.0, 0.0]}))
                    .collect();
                (
                    200,
                    "application/json".into(),
                    json!({"data": data}).to_string().into_bytes(),
                )
            } else if first.contains("/rerank") {
                (200, "application/json".into(), json!({"results": [{"index": 1, "relevance_score": 0.9}, {"index": 0, "relevance_score": 0.1}]}).to_string().into_bytes())
            } else if first.contains("/audio/transcriptions") {
                let has_wav = body.windows(4).any(|w| w == b"RIFF");
                assert!(has_wav, "multipart body must carry a WAV file");
                (
                    200,
                    "application/json".into(),
                    json!({"text": "find photos of a cat"})
                        .to_string()
                        .into_bytes(),
                )
            } else {
                (404, "application/json".into(), b"{}".to_vec())
            }
        });
        let c = ExternalClient::new(&base, "").unwrap();
        let v = c.embed_texts("m", &["a".into(), "b".into()]).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], vec![1.0, 0.0, 0.0]);
        assert!(HITS.load(Ordering::SeqCst) >= 1);
        let scores = c.rerank("m", "q", &["p0".into(), "p1".into()]).unwrap();
        assert_eq!(scores, vec![0.1, 0.9]);
        let text = c.transcribe("whisper-1", &vec![0.0f32; 1600]).unwrap();
        assert_eq!(text, "find photos of a cat");
    }

    #[test]
    fn new_rejects_non_http_base() {
        assert!(ExternalClient::new("ftp://host", "").is_err());
        assert!(ExternalClient::new("http://127.0.0.1:8080/", "").is_ok());
    }
}
