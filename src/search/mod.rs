//! Local AI search: model folder management, index, extraction, embedding,
//! transcription and hybrid ranking.

pub mod models;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
