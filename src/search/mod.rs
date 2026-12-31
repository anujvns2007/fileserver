//! Local AI search: model folder management, index, extraction, embedding,
//! transcription and hybrid ranking.

pub mod asr;
pub mod audio;
pub mod embed;
pub mod extract;
pub mod index;
pub mod models;
pub mod rank;
pub mod rerank;

use std::path::PathBuf;

/// Engine configuration. `owned_models_dir` is true only when `models_dir` is
/// the app's default folder (Remove is offered only for owned folders).
#[derive(Debug, Clone)]
pub struct SearchConfig {
    pub dest: PathBuf,
    pub models_dir: PathBuf,
    pub owned_models_dir: bool,
}

#[derive(Debug)]
pub enum Fail {
    MissingModel(&'static str),
    Io(std::io::Error),
    Decode(String),
    TooLarge,
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::MissingModel(m) => write!(f, "model not installed: {m}"),
            Fail::Io(e) => write!(f, "io: {e}"),
            Fail::Decode(s) => write!(f, "decode: {s}"),
            Fail::TooLarge => write!(f, "file too large"),
        }
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::Io(e)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Chunk {
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_f32_base64")]
    pub vec: Option<Vec<f32>>,
}

/// One record per content hash in `<dest>/search/index.jsonl`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndexRecord {
    pub v: u32,
    pub hash: String,
    pub model: String,
    pub title: String,
    pub source: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub vectors: bool,
    pub chunks: Vec<Chunk>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SearchHit {
    pub hash: String,
    pub title: String,
    pub snippet: String,
    pub chunk_ts: Option<[f32; 2]>,
    pub badges: Vec<String>,
    pub score: f32,
}

/// Vectors are stored as base64 of little-endian f32 bytes (compact index file).
mod opt_f32_base64 {
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Vec<f32>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            None => s.serialize_none(),
            Some(xs) => {
                let mut bytes = Vec::with_capacity(xs.len() * 4);
                for x in xs {
                    bytes.extend_from_slice(&x.to_le_bytes());
                }
                s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
            }
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<f32>>, D::Error> {
        let Some(s) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(s.as_bytes())
            .map_err(serde::de::Error::custom)?;
        if bytes.len() % 4 != 0 {
            return Err(serde::de::Error::custom("vector length not a multiple of 4"));
        }
        Ok(Some(
            bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
        ))
    }
}
