//! Local AI search: model folder management, index, extraction, embedding,
//! transcription and hybrid ranking.

pub mod asr;
pub mod audio;
pub mod embed;
pub mod embed_llama;
pub mod external;
pub mod extract;
pub mod faces;
pub mod geo;
pub mod index;
pub mod models;
pub mod rank;
pub mod rerank;
pub mod settings;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "opt_f32_base64"
    )]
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
            return Err(serde::de::Error::custom(
                "vector length not a multiple of 4",
            ));
        }
        Ok(Some(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

use models::ModelState;

/// One ONNX Runtime environment per process (ort panics/errors on a second `init`).
static ORT_ENV: std::sync::OnceLock<ort::environment::Environment> = std::sync::OnceLock::new();

pub fn ort_env() -> Result<&'static ort::environment::Environment, Fail> {
    if let Some(e) = ORT_ENV.get() {
        return Ok(e);
    }
    match ort::environment::init()
        .with_name("fileserver-search")
        .build()
    {
        Ok(env) => Ok(ORT_ENV.get_or_init(|| env)),
        Err(e) => {
            // Another thread won the init race — reuse its environment.
            if let Some(existing) = ORT_ENV.get() {
                return Ok(existing);
            }
            Err(Fail::Decode(format!("ort env: {e}")))
        }
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct Job {
    pub slug: String,
    pub stored_as: String,
    pub hash: String,
    pub path: PathBuf,
    pub name: String,
    pub mime: String,
    pub category: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelsReady {
    Embed,
    Asr,
    Rerank,
}

/// Whether a stored record should be (re)queued given which models are ready.
pub fn should_reindex(rec: Option<&IndexRecord>, embed: bool, asr: bool) -> bool {
    should_reindex_for(rec, embed, asr, embed::EMBED_MODEL_ID)
}

/// Like `should_reindex`, with the active embedding model id (ONNX or GGUF) as the
/// target: records embedded by the other backend re-embed when the backend changes.
pub fn should_reindex_for(
    rec: Option<&IndexRecord>,
    embed: bool,
    asr: bool,
    embed_model: &str,
) -> bool {
    match rec {
        None => true,
        Some(r) => {
            if r.status == "unavailable_model" {
                return match r.source.as_str() {
                    "media" => asr,
                    "vision" | "text" | "spoken" => embed,
                    _ => embed,
                };
            }
            if r.status == "skipped" {
                return false;
            }
            if r.status == "indexed" && !r.vectors && embed {
                return true;
            }
            if r.status == "indexed" && r.model != embed_model && embed {
                return true;
            }
            false
        }
    }
}

/// Build an IndexRecord from extracted raw chunks (text only; vectors added later by `attach_vectors`).
pub fn chunks_to_record(
    hash: &str,
    title: &str,
    source: &str,
    raw: &[extract::RawChunk],
    status: &str,
    reason: Option<String>,
    vectors: bool,
) -> IndexRecord {
    chunks_to_record_with_model(
        hash,
        title,
        source,
        raw,
        status,
        reason,
        vectors,
        embed::EMBED_MODEL_ID,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn chunks_to_record_with_model(
    hash: &str,
    title: &str,
    source: &str,
    raw: &[extract::RawChunk],
    status: &str,
    reason: Option<String>,
    vectors: bool,
    model_id: &str,
) -> IndexRecord {
    IndexRecord {
        v: 1,
        hash: hash.to_string(),
        model: model_id.to_string(),
        title: title.to_string(),
        source: source.to_string(),
        status: status.to_string(),
        reason,
        vectors,
        chunks: raw
            .iter()
            .map(|c| Chunk {
                kind: c.kind.to_string(),
                text: c.text.clone(),
                ts: c.ts,
                vec: None,
            })
            .collect(),
    }
}

/// Lowercase alphanumeric tokens of a place name ("United Arab Emirates" ->
/// ["united","arab","emirates"], "Tbilisi" -> ["tbilisi"]). Drops 1-2 char words.
fn place_tokens(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() >= 3)
        .collect()
}

/// Image extensions eligible for face detection.
/// Video extensions eligible for frame extraction (thumbnail + vision chunk + faces).
pub fn is_video_name(name: &str) -> bool {
    crate::media::is_video_ext(name)
}

pub fn is_image_name(name: &str) -> bool {
    let e = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        e.as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "tif" | "tiff" | "gif" | "heic" | "heif"
    )
}

/// Visible hashes across all accounts: hash -> owner slug (duplicate sightings use the first owner).
pub fn visible_hashes(store: &crate::store::Store) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for rec in store.devices_snapshot() {
        for e in store.list(&rec.slug) {
            out.entry(e.hash.clone())
                .or_insert_with(|| rec.slug.clone());
        }
    }
    out
}

/// Title list (hash, title, category) across all accounts (first title per hash).
pub fn visible_titles(store: &crate::store::Store) -> Vec<(String, String, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for rec in store.devices_snapshot() {
        for e in store.list(&rec.slug) {
            if seen.insert(e.hash.clone()) {
                out.push((e.hash, e.name, e.category));
            }
        }
    }
    out
}

enum ModelSlot<T> {
    Unloaded,
    Loaded(Option<Arc<T>>),
}

/// ASR runtime: in-process TinyASR or an external OpenAI-compatible endpoint.
#[derive(Clone)]
pub enum AsrBackend {
    Local(Arc<asr::Asr>),
    External(Arc<external::ExternalClient>, String),
}

/// Reranker runtime: in-process MiniLM or an external OpenAI-compatible endpoint.
#[derive(Clone)]
pub enum RerankBackend {
    Local(Arc<rerank::Reranker>),
    External(Arc<external::ExternalClient>, String),
}

impl AsrBackend {
    /// Transcribe 16 kHz mono f32 PCM into segments.
    pub fn transcribe(&self, pcm: &[f32]) -> Result<Vec<asr::Segment>, Fail> {
        match self {
            AsrBackend::Local(a) => a.transcribe(pcm),
            AsrBackend::External(c, model) => {
                let text = c.transcribe(model, pcm)?;
                Ok(if text.is_empty() {
                    Vec::new()
                } else {
                    vec![asr::Segment {
                        ts: [0.0, pcm.len() as f32 / audio::VOICE_SAMPLE_RATE as f32],
                        text,
                    }]
                })
            }
        }
    }
}

impl RerankBackend {
    pub fn score(&self, query: &str, passages: &[String]) -> Result<Vec<f32>, Fail> {
        match self {
            RerankBackend::Local(r) => r.score(query, passages),
            RerankBackend::External(c, model) => c.rerank(model, query, passages),
        }
    }
}

pub struct SearchEngine {
    pub cfg: SearchConfig,
    index: Mutex<index::SearchIndex>,
    tx: Mutex<Option<mpsc::Sender<Job>>>,
    in_flight: Mutex<HashSet<String>>,
    pending: AtomicUsize,
    embed: Mutex<ModelSlot<embed::Embedder>>,
    rerank: Mutex<ModelSlot<RerankBackend>>,
    asr: Mutex<ModelSlot<AsrBackend>>,
    downloading: Mutex<HashSet<String>>,
    /// Models whose files look installed but failed to load into memory.
    load_failed: Mutex<HashSet<String>>,
    progress: Arc<Mutex<HashMap<String, (u64, u64)>>>,
    store: Arc<crate::store::Store>,
    pub max_image_bytes: u64,
    /// Live voice-stream sessions (id -> handle to a TinyASR streaming thread).
    voice_streams: Mutex<HashMap<String, asr::StreamHandle>>,
    /// Global switch: when false new uploads are not indexed (filename search still works).
    indexing_enabled: std::sync::atomic::AtomicBool,
    /// Downloads the user asked to cancel.
    cancel_downloads: Mutex<HashSet<String>>,
    /// Last download error per model id (shown in Settings).
    download_errors: Mutex<HashMap<String, String>>,
    /// Model ids whose current download resumed from a partial file (UI hint).
    download_resumed: Mutex<HashSet<String>>,
    /// Persisted per-model overrides and external endpoints (settings.json).
    settings: Mutex<settings::SearchSettings>,
    /// Buffered PCM for external (non-streaming) ASR voice sessions.
    external_streams: Mutex<HashMap<String, Vec<f32>>>,
    /// Face detection/recognition engine (buffalo_l ONNX), loaded lazily.
    faces: Mutex<ModelSlot<faces::FaceEngine>>,
    /// Per-image face detections + named people (faces.jsonl / people.json).
    face_store: Mutex<faces::FaceStore>,
    /// Per-file coordinates + resolved place names (geo.jsonl).
    geo_store: Mutex<geo::GeoStore>,
}

impl SearchEngine {
    pub fn new(cfg: SearchConfig, store: Arc<crate::store::Store>) -> Arc<SearchEngine> {
        let idx_path = cfg.dest.join("search").join("index.jsonl");
        let idx = index::SearchIndex::open(&idx_path).unwrap_or_else(|_| {
            index::SearchIndex::open(&cfg.dest.join("search").join("index.jsonl")).unwrap()
        });
        let (tx, rx) = mpsc::channel::<Job>();
        let cfg_dest_for_faces = cfg.dest.clone();
        let engine = Arc::new(SearchEngine {
            cfg,
            index: Mutex::new(idx),
            tx: Mutex::new(Some(tx)),
            in_flight: Mutex::new(HashSet::new()),
            pending: AtomicUsize::new(0),
            embed: Mutex::new(ModelSlot::Unloaded),
            rerank: Mutex::new(ModelSlot::Unloaded),
            asr: Mutex::new(ModelSlot::Unloaded),
            downloading: Mutex::new(HashSet::new()),
            load_failed: Mutex::new(HashSet::new()),
            progress: Arc::new(Mutex::new(HashMap::new())),
            store,
            max_image_bytes: 40 * 1024 * 1024,
            voice_streams: Mutex::new(HashMap::new()),
            indexing_enabled: std::sync::atomic::AtomicBool::new(true),
            cancel_downloads: Mutex::new(HashSet::new()),
            download_errors: Mutex::new(HashMap::new()),
            download_resumed: Mutex::new(HashSet::new()),
            settings: Mutex::new(settings::SearchSettings::default()),
            external_streams: Mutex::new(HashMap::new()),
            faces: Mutex::new(ModelSlot::Unloaded),
            face_store: Mutex::new(faces::FaceStore::open(&cfg_dest_for_faces)),
            geo_store: Mutex::new(geo::GeoStore::open(&cfg_dest_for_faces)),
        });
        engine.load_settings();
        // Anything indexed for a file that no longer exists (deleted while the
        // server was down, expired bin items purged at boot) loses its embeddings.
        let swept = engine.sweep_orphans();
        if swept > 0 {
            tracing::info!("search: swept {swept} orphan embedding(s) for deleted files");
        }
        // Worker thread: blocking CPU work, one job at a time.
        let worker = Arc::clone(&engine);
        std::thread::Builder::new()
            .name("search-worker".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let hash = job.hash.clone();
                    let title = job.name.clone();
                    // Untrusted files go through third-party parsers: a panic must not kill the
                    // worker (which would stop indexing for the rest of the process lifetime).
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker.process(job)
                    }));
                    if result.is_err() {
                        tracing::warn!(
                            "search: worker panicked while indexing {hash}; recording as skipped"
                        );
                        if let Ok(mut idx) = worker.index.lock() {
                            let _ = idx.append(&chunks_to_record(
                                &hash,
                                &title,
                                "filename",
                                &[],
                                "skipped",
                                Some("decode_failed".into()),
                                false,
                            ));
                        }
                    }
                    worker.in_flight.lock().unwrap().remove(&hash);
                    worker.pending.fetch_sub(1, Ordering::SeqCst);
                }
            })
            .expect("spawn search worker");
        engine.backfill();
        engine.backfill_faces();
        engine.backfill_geo();
        engine.backfill_video_frames();
        engine
    }

    pub fn enqueue(&self, slug: &str, stored_as: &str, hash: &str) {
        let path = self.store.files_dir(slug).join(stored_as);
        let (name, mime, category) = self
            .store
            .list(slug)
            .into_iter()
            .find(|e| e.stored_as == stored_as)
            .map(|e| (e.name, e.mime, e.category))
            .unwrap_or_else(|| (stored_as.to_string(), String::new(), "file".to_string()));
        self.enqueue_job(Job {
            slug: slug.to_string(),
            stored_as: stored_as.to_string(),
            hash: hash.to_string(),
            path,
            name,
            mime,
            category,
        });
    }

    pub fn enqueue_job(&self, job: Job) {
        if !self.indexing_enabled() {
            return;
        }
        {
            let mut inflight = self.in_flight.lock().unwrap();
            if !inflight.insert(job.hash.clone()) {
                return;
            }
        }
        self.pending.fetch_add(1, Ordering::SeqCst);
        let sent = self
            .tx
            .lock()
            .unwrap()
            .as_ref()
            .map(|tx| tx.send(job).is_ok())
            .unwrap_or(false);
        if !sent {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Queue every visible file that has no record or needs re-processing.
    pub fn backfill(&self) {
        // Readiness comes from the model files on disk, not the lazily-loaded slots:
        // at startup (and right after a model download) nothing is loaded yet.
        self.backfill_with(self.embed_ready(), self.asr_ready());
    }

    fn backfill_with(&self, embed_ready: bool, asr_ready: bool) {
        let embed_model = self.effective_embed_model_id();
        let embed_model = embed_model.as_str();
        let recs: HashMap<String, IndexRecord> = self.index.lock().unwrap().last_by_hash().clone();
        for rec in self.store.devices_snapshot() {
            for e in self.store.list(&rec.slug) {
                if should_reindex_for(recs.get(&e.hash), embed_ready, asr_ready, embed_model) {
                    self.enqueue_job(Job {
                        slug: rec.slug.clone(),
                        stored_as: e.stored_as.clone(),
                        hash: e.hash.clone(),
                        path: self.store.files_dir(&rec.slug).join(&e.stored_as),
                        name: e.name,
                        mime: e.mime,
                        category: e.category,
                    });
                }
            }
        }
    }

    // ---------- effective model configuration (overrides + external) ----------

    fn model_state_of(&self, id: &str) -> ModelState {
        let dir = {
            let s = self.settings.lock().unwrap();
            s.model_dir_for(&self.cfg.models_dir, id)
        };
        models::model_state_in(&dir, id)
    }

    fn external_for(&self, role: &str) -> Option<(String, String, String)> {
        self.settings.lock().unwrap().external_for(role)
    }

    fn embed_backend_is_gguf(&self) -> bool {
        match std::env::var("FILESERVER_EMBED_BACKEND").ok().as_deref() {
            Some("gguf") => true,
            Some("onnx") => false,
            _ => {
                let dir = self
                    .settings
                    .lock()
                    .unwrap()
                    .model_dir_for(&self.cfg.models_dir, "embed-gguf");
                embed_llama::gguf_files_present(&dir)
            }
        }
    }

    /// Model id index records carry for the active embedder (local or external).
    fn effective_embed_model_id(&self) -> String {
        if let Some((base, model, _key)) = self.external_for("embed") {
            return format!("external:{base}#{model}");
        }
        if self.embed_backend_is_gguf() {
            embed_llama::EMBED_GGUF_MODEL_ID.to_string()
        } else {
            embed::EMBED_MODEL_ID.to_string()
        }
    }

    fn embed_ready(&self) -> bool {
        if self.external_for("embed").is_some() {
            return true;
        }
        if self.embed_backend_is_gguf() {
            let dir = self
                .settings
                .lock()
                .unwrap()
                .model_dir_for(&self.cfg.models_dir, "embed-gguf");
            embed_llama::gguf_files_present(&dir)
        } else {
            matches!(self.model_state_of("embed"), ModelState::Ready)
        }
    }

    fn asr_ready(&self) -> bool {
        self.external_for("asr").is_some()
            || matches!(self.model_state_of("asr"), ModelState::Ready)
    }

    fn ensure_embed(&self) -> Option<Arc<embed::Embedder>> {
        let mut slot = self.embed.lock().unwrap();
        if let ModelSlot::Unloaded = *slot {
            let loaded = if let Some((base, model, key)) = self.external_for("embed") {
                match embed::ExternalEmbedder::new(&base, &model, &key) {
                    Ok(e) => Some(Arc::new(embed::Embedder::External(e))),
                    Err(e) => {
                        tracing::warn!("search: external embedder failed: {e}");
                        self.load_failed.lock().unwrap().insert("embed".into());
                        None
                    }
                }
            } else if self.embed_ready() {
                let (gguf_dir, onnx_dir) = {
                    let s = self.settings.lock().unwrap();
                    (
                        s.model_dir_for(&self.cfg.models_dir, "embed-gguf"),
                        s.model_dir_for(&self.cfg.models_dir, "embed"),
                    )
                };
                match embed::Embedder::load_dirs(&gguf_dir, &onnx_dir, self.embed_backend_is_gguf())
                {
                    Ok(e) => Some(Arc::new(e)),
                    Err(e) => {
                        tracing::warn!("search: embed model load failed: {e}");
                        self.load_failed.lock().unwrap().insert("embed".into());
                        None
                    }
                }
            } else {
                None
            };
            *slot = ModelSlot::Loaded(loaded);
        }
        match &*slot {
            ModelSlot::Loaded(Some(e)) => Some(Arc::clone(e)),
            _ => None,
        }
    }

    fn ensure_asr(&self) -> Option<AsrBackend> {
        let mut slot = self.asr.lock().unwrap();
        if let ModelSlot::Unloaded = *slot {
            let loaded = if let Some((base, model, key)) = self.external_for("asr") {
                match external::ExternalClient::new(&base, &key) {
                    Ok(c) => Some(Arc::new(AsrBackend::External(Arc::new(c), model))),
                    Err(e) => {
                        tracing::warn!("search: external asr failed: {e}");
                        self.load_failed.lock().unwrap().insert("asr".into());
                        None
                    }
                }
            } else if matches!(self.model_state_of("asr"), ModelState::Ready) {
                let dir = self
                    .settings
                    .lock()
                    .unwrap()
                    .model_dir_for(&self.cfg.models_dir, "asr");
                match asr::Asr::load(&dir) {
                    Ok(a) => Some(Arc::new(AsrBackend::Local(Arc::new(a)))),
                    Err(e) => {
                        tracing::warn!("search: asr model load failed: {e}");
                        self.load_failed.lock().unwrap().insert("asr".into());
                        None
                    }
                }
            } else {
                None
            };
            *slot = ModelSlot::Loaded(loaded);
        }
        match &*slot {
            ModelSlot::Loaded(Some(a)) => Some((**a).clone()),
            _ => None,
        }
    }

    fn ensure_rerank(&self) -> Option<RerankBackend> {
        let mut slot = self.rerank.lock().unwrap();
        if let ModelSlot::Unloaded = *slot {
            let loaded = if let Some((base, model, key)) = self.external_for("rerank") {
                match external::ExternalClient::new(&base, &key) {
                    Ok(c) => Some(Arc::new(RerankBackend::External(Arc::new(c), model))),
                    Err(e) => {
                        tracing::warn!("search: external rerank failed: {e}");
                        self.load_failed.lock().unwrap().insert("rerank".into());
                        None
                    }
                }
            } else if matches!(self.model_state_of("rerank"), ModelState::Ready) {
                let dir = self
                    .settings
                    .lock()
                    .unwrap()
                    .model_dir_for(&self.cfg.models_dir, "rerank");
                match rerank::Reranker::load(&dir) {
                    Ok(r) => Some(Arc::new(RerankBackend::Local(Arc::new(r)))),
                    Err(e) => {
                        tracing::warn!("search: rerank model load failed: {e}");
                        self.load_failed.lock().unwrap().insert("rerank".into());
                        None
                    }
                }
            } else {
                None
            };
            *slot = ModelSlot::Loaded(loaded);
        }
        match &*slot {
            ModelSlot::Loaded(Some(r)) => Some((**r).clone()),
            _ => None,
        }
    }

    fn faces_ready(&self) -> bool {
        matches!(self.model_state_of("faces"), ModelState::Ready)
    }

    fn ensure_faces(&self) -> Option<Arc<faces::FaceEngine>> {
        let mut slot = self.faces.lock().unwrap();
        if let ModelSlot::Unloaded = *slot {
            let loaded = if self.faces_ready() {
                let dir = self
                    .settings
                    .lock()
                    .unwrap()
                    .model_dir_for(&self.cfg.models_dir, "faces");
                match faces::FaceEngine::load(&dir) {
                    Ok(f) => Some(Arc::new(f)),
                    Err(e) => {
                        tracing::warn!("search: face model load failed: {e}");
                        self.load_failed.lock().unwrap().insert("faces".into());
                        None
                    }
                }
            } else {
                None
            };
            *slot = ModelSlot::Loaded(loaded);
        }
        match &*slot {
            ModelSlot::Loaded(Some(f)) => Some(Arc::clone(f)),
            _ => None,
        }
    }

    /// Process one job: extract, transcribe if needed, embed if a model is ready, append record.
    fn process(&self, job: Job) {
        // Two-stage: a record that already has chunks but no vectors (or a different model id)
        // only needs embedding from the stored text — no second TinyASR pass on long video.
        let existing = self
            .index
            .lock()
            .unwrap()
            .last_by_hash()
            .get(&job.hash)
            .cloned();
        let active_model = self.effective_embed_model_id();
        if let Some(prev) = existing {
            let needs_vectors = prev.status == "indexed"
                && !prev.chunks.is_empty()
                && (!prev.vectors || prev.model != active_model);
            if needs_vectors {
                // Model not ready yet: leave the stored chunks as they are (no re-extraction);
                // backfill re-queues once the model is installed.
                let Some(emb) = self.ensure_embed() else {
                    return;
                };
                {
                    let mut rec = prev;
                    rec.model = active_model.clone();
                    rec.vectors = false;
                    let mut ok = true;
                    let two_stage_frame = if rec.chunks.iter().any(|c| c.kind == "frame") {
                        self.media_frame_path(&job.hash, &job.path, &job.name)
                    } else {
                        None
                    };
                    for c in rec.chunks.iter_mut() {
                        let res = if c.kind == "image" {
                            emb.embed_image(&job.path, &c.text)
                        } else if c.kind == "frame" {
                            match two_stage_frame.as_deref() {
                                Some(fp) => emb.embed_image(fp, &c.text),
                                None => continue,
                            }
                        } else {
                            emb.embed_text(&embed::doc_prefix(&job.name, &c.text), false)
                        };
                        match res {
                            Ok(v) => c.vec = Some(v),
                            Err(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        rec.vectors = true;
                    }
                    let mut idx = self.index.lock().unwrap();
                    let _ = idx.append(&rec);
                    return;
                }
            }
        }
        let ext = extract::extract(&job.path, &job.name, &job.mime, &job.category);
        let mut rec = match ext {
            Ok(mut e) => {
                if e.source == "media" {
                    let asr = self.ensure_asr();
                    match asr {
                        None => chunks_to_record(
                            &job.hash,
                            &job.name,
                            "media",
                            &[],
                            "unavailable_model",
                            Some("asr".into()),
                            false,
                        ),
                        Some(a) => {
                            let mut segs: Vec<asr::Segment> = Vec::new();
                            let mut failed: Option<(String, Option<String>)> = None;
                            let max_secs = 4.0 * 3600.0;
                            let r = audio::decode_to_16k_mono(&job.path, max_secs, |win, start| {
                                match a.transcribe(win) {
                                    // Segments are relative to the window; offset by the window start.
                                    // shortcut: each 10 s window is decoded independently (tinyasr's
                                    // Transcription takes the whole recording); a word split across a
                                    // window boundary can be lost — upgrade to a streaming Session if needed.
                                    Ok(mut s) => {
                                        for mut seg in s.drain(..) {
                                            seg.ts = [seg.ts[0] + start, seg.ts[1] + start];
                                            segs.push(seg);
                                        }
                                        Ok(())
                                    }
                                    Err(e) => Err(e),
                                }
                            });
                            if let Err(e) = r {
                                let reason = match e {
                                    Fail::TooLarge => "too_large".to_string(),
                                    _ => "decode_failed".to_string(),
                                };
                                failed = Some((reason, Some(e.to_string())));
                            }
                            match failed {
                                Some((reason, _)) => chunks_to_record(
                                    &job.hash,
                                    &job.name,
                                    "media",
                                    &[],
                                    "skipped",
                                    Some(reason),
                                    false,
                                ),
                                None => {
                                    let raw = asr::segment_chunks(&segs);
                                    chunks_to_record(
                                        &job.hash, &job.name, "spoken", &raw, "indexed", None,
                                        false,
                                    )
                                }
                            }
                        }
                    }
                } else if e.source == "vision" {
                    let big = std::fs::metadata(&job.path)
                        .map(|m| m.len() > self.max_image_bytes)
                        .unwrap_or(false);
                    if big {
                        chunks_to_record(
                            &job.hash,
                            &job.name,
                            "vision",
                            &[],
                            "skipped",
                            Some("too_large".into()),
                            false,
                        )
                    } else {
                        e.source = "vision";
                        chunks_to_record(
                            &job.hash, &job.name, "vision", &e.chunks, "indexed", None, false,
                        )
                    }
                } else if e.source == "filename" {
                    chunks_to_record(
                        &job.hash,
                        &job.name,
                        "filename",
                        &[],
                        "skipped",
                        Some("unsupported_or_no_text".into()),
                        false,
                    )
                } else {
                    let status = if e.chunks.is_empty() {
                        "skipped"
                    } else {
                        "indexed"
                    };
                    let reason = if e.chunks.is_empty() {
                        Some("no_text".into())
                    } else {
                        None
                    };
                    chunks_to_record(
                        &job.hash, &job.name, e.source, &e.chunks, status, reason, false,
                    )
                }
            }
            Err(e) => {
                let reason = match &e {
                    Fail::Decode(m) if m == "no_text" => "no_text".to_string(),
                    Fail::TooLarge => "too_large".to_string(),
                    _ => "decode_failed".to_string(),
                };
                chunks_to_record(
                    &job.hash,
                    &job.name,
                    "filename",
                    &[],
                    "skipped",
                    Some(reason),
                    false,
                )
            }
        };

        // Record carries the active backend's model id so switching backends re-embeds.
        rec.model = active_model.clone();
        // Location metadata: store the resolved place for every photo/video (also
        // for skipped records so the backfill does not rescan it), and fold the
        // place into the image chunk text so semantic search ("photos from
        // Georgia") and reel themes can use it.
        if geo::is_photo_or_video(&job.name) {
            let place = self.index_geo_for(&job.hash, &job.path);
            if let Some(p) = &place {
                for c in rec.chunks.iter_mut() {
                    if c.kind == "image" && !c.text.to_lowercase().contains(&p.label.to_lowercase())
                    {
                        c.text = format!("{} — {} ({:.3}, {:.3})", c.text, p.label, p.lat, p.lon);
                    }
                }
                // A text chunk for the place so the image is also matched by text
                // embeddings (the vision vector only sees pixels): "photos taken in
                // Georgia" finds the Georgian photos.
                if !rec.chunks.iter().any(|c| c.kind == "place") {
                    let city = p.city.as_deref().unwrap_or("");
                    let country = p.country.as_deref().unwrap_or("");
                    let text = if city.is_empty() {
                        format!("Photo taken in {} ({:.3}, {:.3})", country, p.lat, p.lon)
                    } else {
                        format!(
                            "Photo taken in {}, {} ({:.3}, {:.3})",
                            city, country, p.lat, p.lon
                        )
                    };
                    rec.chunks.push(Chunk {
                        kind: "place".into(),
                        text,
                        ts: None,
                        vec: None,
                    });
                }
            }
        }
        // Video frame: one representative frame is embedded with the vision model
        // and searched by its pixels, like a photo ("visual search" for videos).
        let frame_path = if is_video_name(&job.name) {
            self.media_frame_path(&job.hash, &job.path, &job.name)
        } else {
            None
        };
        if frame_path.is_some() && !rec.chunks.iter().any(|c| c.kind == "frame") {
            // Videos with no spoken chunks and a skipped status become indexed via
            // the frame; an `unavailable_model` (ASR missing) record keeps its
            // status so installing ASR later re-processes it, but still gets the
            // frame chunk.
            if rec.status == "skipped" {
                rec.status = "indexed".into();
                rec.reason = None;
                rec.source = "vision".into();
            }
            if rec.status == "indexed" || rec.status == "unavailable_model" {
                let mut text = job.name.clone();
                if let Some(p) = self.geo_place_for(&job.hash) {
                    text = format!("{} — {} ({:.3}, {:.3})", text, p.label, p.lat, p.lon);
                }
                rec.chunks.insert(
                    0,
                    Chunk {
                        kind: "frame".into(),
                        text,
                        ts: None,
                        vec: None,
                    },
                );
            }
        }

        // Embed chunks if the embed model is ready and the record has work.
        if rec.status == "indexed" || rec.status == "unavailable_model" {
            if let Some(emb) = self.ensure_embed() {
                let mut ok = true;
                for c in rec.chunks.iter_mut() {
                    let image_src: Option<&std::path::Path> = if c.kind == "image" {
                        Some(job.path.as_path())
                    } else if c.kind == "frame" {
                        frame_path.as_deref()
                    } else {
                        None
                    };
                    if let Some(src) = image_src {
                        match emb.embed_image(src, &c.text) {
                            Ok(v) => c.vec = Some(v),
                            Err(_) => {
                                // A frame/vision failure must not block the spoken
                                // chunks: keep embedding the rest.
                                if c.kind == "frame" {
                                    continue;
                                }
                                ok = false;
                                break;
                            }
                        }
                    } else {
                        match emb.embed_text(&embed::doc_prefix(&job.name, &c.text), false) {
                            Ok(v) => c.vec = Some(v),
                            Err(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                }
                if ok {
                    rec.vectors = true;
                }
            }
        } else if rec.status == "skipped" && rec.source == "vision" {
            // image too large or unsupported
        }

        // A file deleted while its job was queued must not land back in the index
        // (or get face embeddings) after the delete's forget() already ran.
        if !self.store_has_hash(&job.hash) {
            return;
        }
        // Faces: detect + embed for images once the face model is installed (photos
        // already indexed get them via backfill_faces).
        if rec.source == "vision"
            || (rec.source == "filename" && is_image_name(&job.name))
            || (is_video_name(&job.name) && frame_path.is_some())
        {
            self.index_faces_for(&job.hash, &job.path);
        }

        let mut idx = self.index.lock().unwrap();
        let _ = idx.append(&rec);
    }

    fn store_has_hash(&self, hash: &str) -> bool {
        self.store
            .devices_snapshot()
            .iter()
            .any(|rec| self.store.list(&rec.slug).iter().any(|e| e.hash == hash))
    }

    fn frame_cache_path(&self, hash: &str) -> Option<PathBuf> {
        let key: String = hash
            .chars()
            .take(64)
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        (!key.is_empty()).then(|| {
            self.cfg
                .dest
                .join("search")
                .join("frames")
                .join(format!("{key}.jpg"))
        })
    }

    fn remove_frame_cache(&self, hashes: &[String]) {
        for h in hashes {
            if let Some(p) = self.frame_cache_path(h) {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    /// Path of the cached representative frame JPEG for a video hash, extracting
    /// it from `video` on first use. None if frame extraction fails.
    fn frame_path_for(&self, hash: &str, video: &std::path::Path) -> Option<PathBuf> {
        let key: String = hash
            .chars()
            .take(64)
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        if key.is_empty() {
            return None;
        }
        let dir = self.cfg.dest.join("search").join("frames");
        let out = dir.join(format!("{key}.jpg"));
        if out.is_file() {
            return Some(out);
        }
        let dur = crate::media::video_duration(video);
        let rgb = crate::media::video_frame(video, crate::media::frame_time(dur), 1024).ok()?;
        let img = image::DynamicImage::ImageRgba8(rgb);
        let mut jpg = Vec::new();
        img.write_to(
            &mut std::io::Cursor::new(&mut jpg),
            image::ImageFormat::Jpeg,
        )
        .ok()?;
        std::fs::create_dir_all(&dir).ok()?;
        let tmp = dir.join(format!(".tmp-{}-{}", key, std::process::id()));
        std::fs::write(&tmp, &jpg).ok()?;
        if std::fs::rename(&tmp, &out).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return out.is_file().then_some(out);
        }
        Some(out)
    }

    /// Frame path for a video job, or None for images / extraction failure.
    fn media_frame_path(&self, hash: &str, path: &std::path::Path, name: &str) -> Option<PathBuf> {
        if !is_video_name(name) {
            return None;
        }
        self.frame_path_for(hash, path)
    }

    /// Detect + store faces for one image hash (no-op without the face model or if
    /// already computed for this model).
    fn index_faces_for(&self, hash: &str, path: &std::path::Path) {
        if !self.faces_ready() {
            return;
        }
        if self
            .face_store
            .lock()
            .unwrap()
            .has_faces(hash, faces::FACE_MODEL_ID)
        {
            return;
        }
        let Some(fe) = self.ensure_faces() else {
            return;
        };
        // Videos: run faces on the extracted representative frame.
        let frame;
        let target: &std::path::Path = if is_video_name(path.to_string_lossy().as_ref()) {
            match self.frame_path_for(hash, path) {
                Some(p) => {
                    frame = p;
                    &frame
                }
                None => return,
            }
        } else {
            path
        };
        match fe.detect_and_embed(target) {
            Ok(raw) => {
                if let Err(e) =
                    self.face_store
                        .lock()
                        .unwrap()
                        .set_faces(hash, faces::FACE_MODEL_ID, raw)
                {
                    tracing::warn!("search: faces save failed for {hash}: {e}");
                }
            }
            Err(e) => tracing::warn!("search: face detect failed for {hash}: {e}"),
        }
    }

    /// Extract coordinates + resolve the place for one photo/video hash and store
    /// it in geo.jsonl (idempotent: an existing record is reused, not rescanned).
    pub fn index_geo_for(&self, hash: &str, path: &std::path::Path) -> Option<geo::GeoPlace> {
        {
            let gs = self.geo_store.lock().unwrap();
            if gs.has(hash) {
                return gs.place(hash).cloned();
            }
        }
        let place = geo::extract_coords(path).and_then(|(lat, lon)| geo::place_for(lat, lon));
        if let Err(e) = self.geo_store.lock().unwrap().set(hash, place.clone()) {
            tracing::warn!("search: geo save failed for {hash}: {e}");
        }
        place
    }

    /// Scan visible photos/videos that have no geo record yet (background thread).
    /// Records a `place: null` entry for files without usable coordinates so the
    /// scan is not repeated on the next start.
    pub fn backfill_geo(self: &Arc<Self>) {
        let engine = Arc::clone(self);
        std::thread::Builder::new()
            .name("geo-backfill".into())
            .spawn(move || {
                let mut listed = HashSet::new();
                let mut todo: Vec<(String, PathBuf)> = Vec::new();
                for rec in engine.store.devices_snapshot() {
                    for e in engine.store.list(&rec.slug) {
                        if !listed.insert(e.hash.clone())
                            || !geo::is_photo_or_video(&e.name)
                            || engine.geo_store.lock().unwrap().has(&e.hash)
                        {
                            continue;
                        }
                        todo.push((
                            e.hash.clone(),
                            engine.store.files_dir(&rec.slug).join(&e.stored_as),
                        ));
                    }
                }
                for (hash, path) in todo {
                    if !engine.store_has_hash(&hash) {
                        continue;
                    }
                    if engine.index_geo_for(&hash, &path).is_some() {
                        engine.attach_place_to_record(&hash);
                    }
                }
            })
            .ok();
    }

    /// Add the representative video frame chunk to an already-indexed record
    /// (indexed before video frames existed): extract the frame if needed, embed
    /// it with the vision model, append the record. No-op for non-videos, missing
    /// records, or records that already have a frame chunk.
    pub fn attach_frame_to_record(&self, hash: &str, path: &std::path::Path, name: &str) {
        if !is_video_name(name) {
            return;
        }
        let existing = self.index.lock().unwrap().last_by_hash().get(hash).cloned();
        let Some(mut rec) = existing else {
            return;
        };
        if rec.chunks.iter().any(|c| c.kind == "frame") {
            return;
        }
        if rec.status != "indexed" && rec.status != "unavailable_model" {
            return;
        }
        let Some(frame) = self.frame_path_for(hash, path) else {
            return;
        };
        let mut text = name.to_string();
        if let Some(p) = self.geo_place_for(hash) {
            text = format!("{} — {} ({:.3}, {:.3})", text, p.label, p.lat, p.lon);
        }
        let mut chunk = Chunk {
            kind: "frame".into(),
            text,
            ts: None,
            vec: None,
        };
        if let Some(emb) = self.ensure_embed() {
            if let Ok(v) = emb.embed_image(&frame, &chunk.text) {
                chunk.vec = Some(v);
            }
        }
        rec.chunks.insert(0, chunk);
        let mut idx = self.index.lock().unwrap();
        let _ = idx.append(&rec);
    }

    /// Scan visible videos that have an indexed record without a frame chunk and
    /// attach their representative frame (background thread, startup).
    pub fn backfill_video_frames(self: &Arc<Self>) {
        let engine = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("video-frames".into())
            .spawn(move || {
                let mut listed = HashSet::new();
                let mut todo: Vec<(String, PathBuf, String)> = Vec::new();
                {
                    let idx = engine.index.lock().unwrap();
                    let recs = idx.last_by_hash();
                    for rec in engine.store.devices_snapshot() {
                        for e in engine.store.list(&rec.slug) {
                            if !listed.insert(e.hash.clone()) || !is_video_name(&e.name) {
                                continue;
                            }
                            let Some(irec) = recs.get(&e.hash) else {
                                continue;
                            };
                            if (irec.status == "indexed" || irec.status == "unavailable_model")
                                && !irec.chunks.iter().any(|c| c.kind == "frame")
                            {
                                todo.push((
                                    e.hash.clone(),
                                    engine.store.files_dir(&rec.slug).join(&e.stored_as),
                                    e.name,
                                ));
                            }
                        }
                    }
                }
                for (hash, path, name) in todo {
                    if engine.store_has_hash(&hash) {
                        engine.attach_frame_to_record(&hash, &path, &name);
                    }
                }
            });
    }

    /// Fold the resolved place into an already-indexed record (records embedded
    /// before geo existed): add the place text chunk, embed it, append the record.
    /// No-op when the record is missing, skipped, or already has a place chunk.
    pub fn attach_place_to_record(&self, hash: &str) {
        let Some(place) = self.geo_place_for(hash) else {
            return;
        };
        let existing = self.index.lock().unwrap().last_by_hash().get(hash).cloned();
        let Some(mut rec) = existing else {
            return;
        };
        if rec.status != "indexed" || rec.chunks.iter().any(|c| c.kind == "place") {
            return;
        }
        let city = place.city.as_deref().unwrap_or("");
        let country = place.country.as_deref().unwrap_or("");
        let text = if city.is_empty() {
            format!(
                "Photo taken in {} ({:.3}, {:.3})",
                country, place.lat, place.lon
            )
        } else {
            format!(
                "Photo taken in {}, {} ({:.3}, {:.3})",
                city, country, place.lat, place.lon
            )
        };
        let mut chunk = Chunk {
            kind: "place".into(),
            text,
            ts: None,
            vec: None,
        };
        if let Some(emb) = self.ensure_embed() {
            if let Ok(v) = emb.embed_text(&embed::doc_prefix(&rec.title, &chunk.text), false) {
                chunk.vec = Some(v);
                rec.vectors = true;
            }
        }
        rec.chunks.push(chunk);
        let mut idx = self.index.lock().unwrap();
        let _ = idx.append(&rec);
    }

    /// Queue face detection for every visible image that has no faces yet
    /// (runs on a background thread so callers such as startup/settings never block).
    pub fn backfill_faces(self: &Arc<Self>) {
        if !self.faces_ready() {
            return;
        }
        let engine = Arc::clone(self);
        std::thread::spawn(move || {
            let Some(fe) = engine.ensure_faces() else {
                return;
            };
            let have: HashSet<String> = engine
                .face_store
                .lock()
                .unwrap()
                .faces_for_model(faces::FACE_MODEL_ID)
                .into_iter()
                .map(|r| r.hash.clone())
                .collect();
            let mut todo: Vec<(String, PathBuf)> = Vec::new();
            let mut listed = HashSet::new();
            for rec in engine.store.devices_snapshot() {
                for e in engine.store.list(&rec.slug) {
                    let media = is_image_name(&e.name) || is_video_name(&e.name);
                    if !listed.insert(e.hash.clone()) || !media || have.contains(&e.hash) {
                        continue;
                    }
                    todo.push((
                        e.hash.clone(),
                        engine.store.files_dir(&rec.slug).join(&e.stored_as),
                    ));
                }
            }
            for (hash, path) in todo {
                match fe.detect_and_embed(&path) {
                    Ok(raw) => {
                        if let Err(e) = engine.face_store.lock().unwrap().set_faces(
                            &hash,
                            faces::FACE_MODEL_ID,
                            raw,
                        ) {
                            tracing::warn!("search: faces save failed for {hash}: {e}");
                        }
                    }
                    Err(e) => tracing::warn!("search: face detect failed for {hash}: {e}"),
                }
            }
        });
    }

    /// Faces for one file hash (bboxes in original pixels + label/recognized/score).
    pub fn faces_json(&self, hash: &str) -> serde_json::Value {
        let fs = self.face_store.lock().unwrap();
        let rec = fs.get(hash);
        let list: Vec<serde_json::Value> = rec
            .map(|r| {
                r.faces
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        let (label, recognized) = match fs.label_for(f) {
                            Some((l, r)) => (Some(l), r),
                            None => (None, false),
                        };
                        serde_json::json!({
                            "index": i, "bbox": f.bbox, "score": f.score,
                            "label": label, "recognized": recognized,
                            "tagged": f.tag.is_some(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        serde_json::json!({"ok": true, "hash": hash, "faces": list, "model_ready": self.faces_ready()})
    }

    /// Geo info for one hash (coordinates + resolved place, or null).
    pub fn geo_json(&self, hash: &str) -> serde_json::Value {
        let gs = self.geo_store.lock().unwrap();
        match gs.place(hash) {
            Some(p) => serde_json::json!({"ok": true, "hash": hash, "place": p}),
            None => serde_json::json!({"ok": true, "hash": hash, "place": null}),
        }
    }

    /// Places present in the visible library, grouped by place key: each entry has
    /// `key`, `label`, `city`, `country`, `cc`, `lat`, `lon` (mean of its points),
    /// `count` and the photo hashes.
    pub fn geo_places(&self, filters: &rank::Filters) -> Vec<serde_json::Value> {
        let gs = self.geo_store.lock().unwrap();
        let mut groups: HashMap<String, (geo::GeoPlace, Vec<String>, f64, f64)> = HashMap::new();
        for rec in gs.records() {
            let Some(p) = &rec.place else {
                continue;
            };
            if !filters.visible.contains_key(&rec.hash) {
                continue;
            }
            if !filters.devices.is_empty()
                && !filters
                    .devices
                    .iter()
                    .any(|d| filters.visible.get(&rec.hash) == Some(d))
            {
                continue;
            }
            let e = groups
                .entry(p.key.clone())
                .or_insert_with(|| (p.clone(), Vec::new(), 0.0, 0.0));
            e.1.push(rec.hash.clone());
            e.2 += p.lat;
            e.3 += p.lon;
        }
        let mut out: Vec<serde_json::Value> = groups
            .into_iter()
            .map(|(key, (p, hashes, slat, slon))| {
                let n = hashes.len() as f64;
                serde_json::json!({
                    "key": key, "label": p.label, "city": p.city, "country": p.country,
                    "cc": p.cc, "lat": slat / n, "lon": slon / n,
                    "count": hashes.len(), "hashes": hashes,
                })
            })
            .collect();
        out.sort_by(|a, b| {
            b["count"]
                .as_u64()
                .cmp(&a["count"].as_u64())
                .then_with(|| a["label"].as_str().cmp(&b["label"].as_str()))
        });
        out
    }

    /// Hashes with coordinates within `radius_km` of (lat, lon), visible to filter.
    pub fn geo_near(
        &self,
        lat: f64,
        lon: f64,
        radius_km: f64,
        filters: &rank::Filters,
    ) -> Vec<String> {
        let gs = self.geo_store.lock().unwrap();
        let mut out = Vec::new();
        for rec in gs.records() {
            let Some(p) = &rec.place else {
                continue;
            };
            if !filters.visible.contains_key(&rec.hash) {
                continue;
            }
            if !filters.devices.is_empty()
                && !filters
                    .devices
                    .iter()
                    .any(|d| filters.visible.get(&rec.hash) == Some(d))
            {
                continue;
            }
            if geo::haversine_km(lat, lon, p.lat, p.lon) <= radius_km {
                out.push(rec.hash.clone());
            }
        }
        out.sort();
        out
    }

    /// Place label for one hash (used for badges / reel tags).
    pub fn geo_place_for(&self, hash: &str) -> Option<geo::GeoPlace> {
        self.geo_store.lock().unwrap().place(hash).cloned()
    }

    /// Named people with the hashes of photos where they appear (explicit tag or
    /// recognized face), sorted by count desc then name. Used for person reels.
    pub fn people_hashes(&self) -> Vec<(String, Vec<String>)> {
        let fs = self.face_store.lock().unwrap();
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        for rec in fs.faces_for_model(faces::FACE_MODEL_ID) {
            let mut seen: Vec<String> = Vec::new();
            for f in &rec.faces {
                if let Some((label, _rec)) = fs.label_for(f) {
                    if !seen.iter().any(|n| n.eq_ignore_ascii_case(&label)) {
                        seen.push(label);
                    }
                }
            }
            for label in seen {
                // Keep the canonical display spelling from people.json when it exists.
                let name = fs
                    .people()
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(&label))
                    .map(|p| p.name.clone())
                    .unwrap_or(label);
                by_name.entry(name).or_default().push(rec.hash.clone());
            }
        }
        let mut out: Vec<(String, Vec<String>)> = by_name.into_iter().collect();
        out.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// `(key, label)` of the hash's place for library listings, or None.
    pub fn geo_key_label(&self, hash: &str) -> Option<(String, String)> {
        self.geo_store
            .lock()
            .unwrap()
            .place(hash)
            .map(|p| (p.key.clone(), p.label.clone()))
    }

    /// Tokens that come from the hash's place (key/country/city) — used to keep
    /// daily reel themes free of place names (those belong to place reels).
    pub fn place_tag_tokens(&self, hash: &str) -> HashSet<String> {
        let mut out = HashSet::new();
        if let Some(p) = self.geo_place_for(hash) {
            out.insert(p.key.to_lowercase());
            for t in [p.country.as_deref(), p.city.as_deref()]
                .into_iter()
                .flatten()
            {
                for tok in place_tokens(t) {
                    out.insert(tok);
                }
            }
        }
        out
    }

    /// Record a geo place for a hash directly (tests, imports).
    pub fn set_geo_place(&self, hash: &str, place: Option<geo::GeoPlace>) -> std::io::Result<()> {
        self.geo_store.lock().unwrap().set(hash, place)
    }

    /// Seed one tagged face for a hash (tests: skips the ONNX face model).
    #[cfg(test)]
    pub fn seed_face_for_test(&self, hash: &str, name: &str) {
        let mut emb = vec![0.0f32; faces::FACE_DIM];
        emb[0] = 1.0;
        let mut fs = self.face_store.lock().unwrap();
        fs.set_faces(
            hash,
            faces::FACE_MODEL_ID,
            vec![faces::RawFace {
                bbox: [0.0, 0.0, 10.0, 10.0],
                score: 0.9,
                emb,
            }],
        )
        .unwrap();
        fs.tag_face(hash, 0, name).unwrap();
    }

    /// Hashes whose place key (or country/city label, case-insensitive) is in
    /// `filters.places` — any-match.
    fn geo_hashes_for_places(&self, filters: &rank::Filters) -> HashSet<String> {
        let wants: Vec<String> = filters.places.iter().map(|p| p.to_lowercase()).collect();
        let gs = self.geo_store.lock().unwrap();
        let mut out = HashSet::new();
        for rec in gs.records() {
            let Some(p) = &rec.place else {
                continue;
            };
            let city = p.city.as_deref().unwrap_or("").to_lowercase();
            let country = p.country.as_deref().unwrap_or("").to_lowercase();
            let label = p.label.to_lowercase();
            if wants.iter().any(|w| {
                *w == p.key.to_lowercase()
                    || *w == city
                    || *w == country
                    || *w == label
                    || p.key.to_lowercase().starts_with(&format!("{w}-"))
            }) {
                out.insert(rec.hash.clone());
            }
        }
        out
    }

    /// JPEG crop of face `idx` in `hash` (for face chips in the UI).
    pub fn face_crop_jpeg(&self, hash: &str, idx: usize) -> Result<Vec<u8>, String> {
        let (bbox, file) = {
            let fs = self.face_store.lock().unwrap();
            let rec = fs
                .get(hash)
                .ok_or_else(|| "no faces for this photo".to_string())?;
            let f = rec
                .faces
                .get(idx)
                .ok_or_else(|| "face index out of range".to_string())?;
            (
                f.bbox,
                self.file_path_for_hash(hash)
                    .ok_or_else(|| "file not found".to_string())?,
            )
        };
        let (rgba, orientation) = crate::media::decode_image(&file)?;
        let mut img = image::DynamicImage::ImageRgba8(rgba);
        img.apply_orientation(orientation);
        let crop = faces::face_crop(&img, bbox, 160);
        let mut out = Vec::new();
        let mut cur = std::io::Cursor::new(&mut out);
        image::DynamicImage::ImageRgb8(crop)
            .write_to(&mut cur, image::ImageFormat::Jpeg)
            .map_err(|e| e.to_string())?;
        Ok(out)
    }

    fn file_path_for_hash(&self, hash: &str) -> Option<PathBuf> {
        for rec in self.store.devices_snapshot() {
            for e in self.store.list(&rec.slug) {
                if e.hash == hash {
                    return Some(self.store.files_dir(&rec.slug).join(&e.stored_as));
                }
            }
        }
        None
    }

    /// Tag face `idx` of `hash` with a name (empty clears it).
    pub fn tag_face(
        &self,
        hash: &str,
        idx: usize,
        name: &str,
    ) -> Result<serde_json::Value, String> {
        {
            let mut fs = self.face_store.lock().unwrap();
            fs.tag_face(hash, idx, name)?;
        }
        Ok(self.faces_json(hash))
    }

    /// Remove a named person (clears its tags everywhere).
    pub fn delete_person(&self, id: &str) -> Result<serde_json::Value, String> {
        let removed = self.face_store.lock().unwrap().delete_person(id)?;
        Ok(serde_json::json!({"ok": true, "removed": removed}))
    }

    /// People with counts of tagged/recognized faces across all stored images.
    pub fn people_json(&self) -> serde_json::Value {
        let fs = self.face_store.lock().unwrap();
        let people: Vec<serde_json::Value> = fs
            .people()
            .iter()
            .map(|p| {
                let recs = fs.faces_for_model(faces::FACE_MODEL_ID);
                let mut tagged = 0usize;
                let mut recognized = 0usize;
                for r in &recs {
                    for f in &r.faces {
                        match fs.label_for(f) {
                            Some((l, rec)) if l.eq_ignore_ascii_case(&p.name) => {
                                if rec { recognized += 1 } else { tagged += 1 }
                            }
                            _ => {}
                        }
                    }
                }
                serde_json::json!({"id": p.id, "name": p.name, "refs": p.embeds.len(), "tagged": tagged, "recognized": recognized})
            })
            .collect();
        serde_json::json!({"ok": true, "people": people})
    }

    /// Short people phrase for a photo, e.g. "faces: Anuj, Priya" (None when untagged).
    fn face_labels_phrase(&self, hash: &str) -> Option<String> {
        let fs = self.face_store.lock().unwrap();
        let rec = fs.get(hash)?;
        let mut names: Vec<String> = Vec::new();
        for f in &rec.faces {
            if let Some((l, _)) = fs.label_for(f) {
                if !names.iter().any(|n| n.eq_ignore_ascii_case(&l)) {
                    names.push(l);
                }
            }
        }
        if names.is_empty() {
            None
        } else {
            Some(format!("faces: {}", names.join(", ")))
        }
    }

    /// Search photos by a person's name: explicit tags + recognized faces.
    pub fn search_person(
        &self,
        name: &str,
        filters: &rank::Filters,
        limit: usize,
    ) -> Vec<serde_json::Value> {
        let want = name.trim().to_lowercase();
        if want.is_empty() {
            return Vec::new();
        }
        let fs = self.face_store.lock().unwrap();
        let mut hits: Vec<(String, f32, String, bool)> = Vec::new();
        for rec in fs.faces_for_model(faces::FACE_MODEL_ID) {
            if !filters.visible.contains_key(&rec.hash) {
                continue;
            }
            if !filters.devices.is_empty()
                && !filters
                    .devices
                    .iter()
                    .any(|d| filters.visible.get(&rec.hash) == Some(d))
            {
                continue;
            }
            for f in &rec.faces {
                if let Some((label, recognized)) = fs.label_for(f) {
                    if label.to_lowercase() == want {
                        hits.push((rec.hash.clone(), f.score, label, recognized));
                        break;
                    }
                }
            }
        }
        drop(fs);
        let mut out = Vec::new();
        for (hash, score, label, recognized) in hits.into_iter().take(limit) {
            let (name_f, stored_as, device, category, mime, size, received) = self.lookup(&hash);
            if name_f.is_empty() && stored_as.is_empty() {
                continue;
            }
            if !filters.kinds.is_empty()
                && !filters
                    .kinds
                    .iter()
                    .any(|k| rank::kind_matches(k, &category, &mime, &name_f))
            {
                continue;
            }
            if !filters.places.is_empty() && !filters.geo_hashes.contains(&hash) {
                continue;
            }
            let mut badges: Vec<String> = vec![if recognized {
                "face match"
            } else {
                "tagged face"
            }
            .to_string()];
            if let Some(p) = self.geo_place_for(&hash) {
                badges.push(format!("place: {}", p.label));
            }
            out.push(serde_json::json!({
                "name": name_f, "stored_as": stored_as, "device": device, "category": category,
                "mime": mime, "size": size, "received": received, "score": score as f64 + 1.0,
                "snippet": format!("Face: {label}"), "badges": badges,
                "chunk_ts": null, "hash": hash,
            }));
        }
        out
    }

    /// Sync search (called via spawn_blocking from the HTTP handler).
    pub fn search(
        &self,
        query: &str,
        mut filters: rank::Filters,
        limit: usize,
    ) -> serde_json::Value {
        let limit = limit.clamp(1, 50);
        let q = query.trim();
        let missing = self.models_missing();
        if !filters.places.is_empty() && filters.geo_hashes.is_empty() {
            filters.geo_hashes = self.geo_hashes_for_places(&filters);
        }
        if q.is_empty() {
            return serde_json::json!({"ok": true, "mode": "empty", "results": [], "models_missing": missing, "query": q});
        }
        let embed = self.ensure_embed();
        let rerank = self.ensure_rerank();

        // Without the embed model, search the text the worker already extracted
        // (chunk text + filenames) lexically — no vectors, no model needed.
        let qvec = match embed.as_ref() {
            Some(e) => match e.embed_text(q, true) {
                Ok(v) => Some(v),
                Err(err) => {
                    return serde_json::json!({"ok": false, "error": err.to_string(), "models_missing": missing})
                }
            },
            None => None,
        };

        let (candidates, _titles) = self.gather_candidates(&filters);
        let (mut rows, mode) = rank::rank_candidates(
            q,
            &candidates,
            qvec.as_deref(),
            &filters,
            rank::TOP_CANDIDATES.max(limit),
        );

        // Rerank top candidates when the reranker is ready.
        if let Some(rr) = rerank {
            if !rows.is_empty() {
                let passages: Vec<String> = rows
                    .iter()
                    .map(|r| {
                        if r.kind == "spoken" || r.kind == "text" {
                            // Passage is the winning chunk, not the first chunk of the file.
                            format!("{}: {}", r.title, r.chunk_text)
                        } else {
                            r.title.clone()
                        }
                    })
                    .collect();
                if let Ok(scores) = rr.score(q, &passages) {
                    if scores.len() == rows.len() {
                        let order = rerank::order_by_score(&scores);
                        let mut new_rows: Vec<rank::Scored> = Vec::with_capacity(rows.len());
                        for i in order {
                            let mut r = rows[i].clone();
                            r.score = scores[i];
                            new_rows.push(r);
                        }
                        rows = new_rows;
                    }
                }
            }
        }
        rows.truncate(limit);
        // Person-name search: photos tagged/recognized as this person rank first.
        let person_hits = self.search_person(q, &filters, limit);
        let person_hashes: HashSet<String> = person_hits
            .iter()
            .filter_map(|r| r["hash"].as_str().map(str::to_string))
            .collect();
        let mut results: Vec<serde_json::Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for r in &person_hits {
            if let Some(h) = r["hash"].as_str() {
                if seen.insert(h.to_string()) {
                    results.push(r.clone());
                }
            }
        }
        for r in &rows {
            if results.len() >= limit {
                break;
            }
            if seen.contains(&r.hash) || person_hashes.contains(&r.hash) {
                continue;
            }
            seen.insert(r.hash.clone());
            let (name, stored_as, device, category, mime, size, received) = self.lookup(&r.hash);
            let mut badges = r.badges.clone();
            if let Some(faces) = self.face_labels_phrase(&r.hash) {
                badges.push(faces.clone());
            }
            if let Some(p) = self.geo_place_for(&r.hash) {
                badges.push(format!("place: {}", p.label));
            }
            results.push(serde_json::json!({
                "name": name, "stored_as": stored_as, "device": device, "category": category, "mime": mime,
                "size": size, "received": received, "score": r.score, "snippet": r.snippet,
                "badges": badges, "chunk_ts": r.chunk_ts, "hash": r.hash,
            }));
        }

        serde_json::json!({"ok": true, "mode": mode, "results": results, "models_missing": missing, "query": q})
    }

    fn gather_candidates(
        &self,
        _filters: &rank::Filters,
    ) -> (Vec<rank::Candidate>, Vec<(String, String, String)>) {
        let mut out = Vec::new();
        let mut titles = Vec::new();
        let mut seen = HashSet::new();
        let mut per_hash: HashMap<String, (String, String, String)> = HashMap::new(); // hash -> (title, category, mime)
        for rec in self.store.devices_snapshot() {
            for e in self.store.list(&rec.slug) {
                if seen.insert(e.hash.clone()) {
                    titles.push((e.hash.clone(), e.name.clone(), e.category.clone()));
                }
                per_hash
                    .entry(e.hash.clone())
                    .or_insert_with(|| (e.name.clone(), e.category.clone(), e.mime.clone()));
            }
        }
        let idx = self.index.lock().unwrap();
        let mut with_chunks: HashSet<String> = HashSet::new();
        for rec in idx.last_by_hash().values() {
            let Some((title, category, _mime)) = per_hash.get(&rec.hash) else {
                continue;
            };
            for c in &rec.chunks {
                with_chunks.insert(rec.hash.clone());
                out.push(rank::Candidate {
                    hash: rec.hash.clone(),
                    title: title.clone(),
                    chunk_text: c.text.clone(),
                    kind: c.kind.clone(),
                    ts: c.ts,
                    vec: c.vec.clone(),
                    lex_filename: false,
                    category: category.clone(),
                });
            }
        }
        // Skipped/pending files (HEIC, scanned PDF, no audio, not yet indexed) have no
        // chunks but must stay searchable by filename — add a title-only candidate.
        for (hash, (title, category, _mime)) in &per_hash {
            if !with_chunks.contains(hash) {
                out.push(rank::Candidate {
                    hash: hash.clone(),
                    title: title.clone(),
                    chunk_text: String::new(),
                    kind: "filename".into(),
                    ts: None,
                    vec: None,
                    lex_filename: true,
                    category: category.clone(),
                });
            }
        }
        (out, titles)
    }

    /// (name, stored_as, device, category, mime, size, received) for a hash.
    fn lookup(&self, hash: &str) -> (String, String, String, String, String, i64, String) {
        for rec in self.store.devices_snapshot() {
            for e in self.store.list(&rec.slug) {
                if e.hash == hash {
                    return (
                        e.name,
                        e.stored_as,
                        rec.slug.clone(),
                        e.category,
                        e.mime,
                        e.size,
                        e.received,
                    );
                }
            }
        }
        (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            0,
            String::new(),
        )
    }

    /// Models a caller cannot rely on right now: not installed, invalid on disk,
    /// or installed but failed to load (e.g. a corrupt model of the right size).
    fn models_missing(&self) -> Vec<&'static str> {
        let failed = self.load_failed.lock().unwrap().clone();
        let mut out = Vec::new();
        let embed_id = if self.embed_backend_is_gguf() {
            "embed-gguf"
        } else {
            "embed"
        };
        for id in [embed_id, "rerank", "asr"] {
            let key = if id == "embed-gguf" { "embed" } else { id };
            let external = self.external_for(key).is_some();
            if !external
                && (failed.contains(key) || !matches!(self.model_state_of(id), ModelState::Ready))
            {
                out.push(key);
            }
        }
        out
    }

    pub fn voice_search(
        &self,
        wav: &[u8],
        filters: rank::Filters,
        limit: usize,
    ) -> Result<serde_json::Value, (u16, String)> {
        let pcm = match audio::parse_wav_16k(wav) {
            Ok(v) => v,
            Err(e) => return Err((400, format!("invalid wav: {e}"))),
        };
        let asr = match self.ensure_asr() {
            Some(a) => a,
            None => return Err((503, "speech model not installed".into())),
        };
        let silent = pcm.iter().all(|s| s.abs() < 1e-4);
        if silent || pcm.is_empty() {
            return Ok(
                serde_json::json!({"ok": true, "transcript": "", "results": [], "mode": "empty", "models_missing": self.models_missing()}),
            );
        }
        let segs = asr.transcribe(&pcm).map_err(|e| (500, e.to_string()))?;
        let transcript: String = segs
            .iter()
            .map(|s| s.text.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if transcript.trim().is_empty() {
            return Ok(
                serde_json::json!({"ok": true, "transcript": "", "results": [], "mode": "empty", "models_missing": self.models_missing()}),
            );
        }
        let mut res = self.search(&transcript, filters, limit);
        res["transcript"] = serde_json::json!(transcript);
        Ok(res)
    }

    /// Live streaming voice search: one chunk of 16 kHz mono i16 LE PCM.
    /// `session_id` is client-generated; on `final_chunk` the session is finished
    /// and the final transcript is searched (`final: true`, results included).
    pub fn voice_stream_chunk(
        &self,
        session_id: &str,
        pcm_i16_le: &[u8],
        final_chunk: bool,
        filters: rank::Filters,
        limit: usize,
    ) -> Result<serde_json::Value, (u16, String)> {
        if session_id.is_empty() || session_id.len() > 64 {
            return Err((400, "missing session id".into()));
        }
        if pcm_i16_le.len() % 2 != 0 {
            return Err((400, "pcm body must be i16 LE (even length)".into()));
        }
        let mut pcm: Vec<f32> = Vec::with_capacity(pcm_i16_le.len() / 2);
        for c in pcm_i16_le.as_chunks::<2>().0 {
            pcm.push(i16::from_le_bytes(*c) as f32 / 32768.0);
        }
        let asr = match self.ensure_asr() {
            Some(a) => a,
            None => return Err((503, "speech model not installed".into())),
        };
        let upd = match &asr {
            AsrBackend::Local(local) => {
                let handle = {
                    let mut map = self.voice_streams.lock().unwrap();
                    if let Some(h) = map.get(session_id) {
                        h.clone()
                    } else {
                        let h = local.start_stream().map_err(|e| (500, e.to_string()))?;
                        map.insert(session_id.to_string(), h.clone());
                        h
                    }
                };
                if final_chunk {
                    let r = handle.finish().map_err(|e| (500, e.to_string()));
                    self.voice_streams.lock().unwrap().remove(session_id);
                    r?
                } else {
                    handle.push(&pcm).map_err(|e| (500, e.to_string()))?
                }
            }
            AsrBackend::External(_, _) => {
                // OpenAI-compatible transcription is request/response (no live
                // partials): buffer the session's PCM and transcribe on finish.
                if final_chunk {
                    let all = {
                        let mut map = self.external_streams.lock().unwrap();
                        let mut buf = map.remove(session_id).unwrap_or_default();
                        buf.extend_from_slice(&pcm);
                        buf
                    };
                    let text = asr.transcribe(&all).map_err(|e| (500, e.to_string()))?;
                    let text = text
                        .into_iter()
                        .map(|s| s.text)
                        .collect::<Vec<_>>()
                        .join(" ");
                    asr::StreamUpdate {
                        text: text.clone(),
                        final_text: text,
                        ended: true,
                    }
                } else {
                    self.external_streams
                        .lock()
                        .unwrap()
                        .entry(session_id.to_string())
                        .or_default()
                        .extend_from_slice(&pcm);
                    asr::StreamUpdate {
                        text: String::new(),
                        final_text: String::new(),
                        ended: false,
                    }
                }
            }
        };
        if !final_chunk {
            return Ok(serde_json::json!({
                "ok": true, "final": false,
                "text": upd.text,
                "final_text": upd.final_text,
                "models_missing": self.models_missing(),
            }));
        }
        // Final chunk: search the final transcript with the same pipeline as voice_search.
        let transcript = upd.final_text.trim().to_string();
        if transcript.is_empty() {
            return Ok(serde_json::json!({
                "ok": true, "final": true, "transcript": "", "results": [],
                "mode": "empty", "models_missing": self.models_missing(),
            }));
        }
        let mut res = self.search(&transcript, filters, limit);
        res["final"] = serde_json::json!(true);
        res["transcript"] = serde_json::json!(transcript);
        Ok(res)
    }

    // ---------- settings (toggle, per-model folders/repos, external endpoints) ----------
    fn settings_path(&self) -> PathBuf {
        self.cfg.dest.join("search").join("settings.json")
    }

    pub fn indexing_enabled(&self) -> bool {
        self.indexing_enabled.load(Ordering::SeqCst)
    }

    /// Load persisted settings at startup and apply the indexing toggle.
    pub fn load_settings(&self) {
        let s = settings::SearchSettings::load(&self.settings_path());
        self.indexing_enabled
            .store(s.indexing_enabled, Ordering::SeqCst);
        *self.settings.lock().unwrap() = s;
    }

    fn save_settings(&self, s: &settings::SearchSettings) -> Result<(), String> {
        s.save(&self.settings_path())
    }

    pub fn set_indexing_enabled(&self, on: bool) -> Result<(), String> {
        self.indexing_enabled.store(on, Ordering::SeqCst);
        let snapshot = {
            let mut s = self.settings.lock().unwrap();
            s.indexing_enabled = on;
            s.clone()
        };
        self.save_settings(&snapshot)?;
        if on {
            self.backfill();
        }
        Ok(())
    }

    /// Current Hugging Face mirror override: `FILESERVER_HF_BASE_URL` (set by
    /// `--hf-base-url`) or `<models_dir>/sources.json`'s `hf_base_url`.
    pub fn mirror_url(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.cfg.models_dir.join("sources.json")).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        v.get("hf_base_url")
            .and_then(|u| u.as_str())
            .map(str::to_string)
    }

    /// True when the download host is forced by `--hf-base-url` / env.
    pub fn mirror_locked_by_env(&self) -> bool {
        std::env::var("FILESERVER_HF_BASE_URL")
            .map(|u| u.starts_with("http://") || u.starts_with("https://"))
            .unwrap_or(false)
    }

    /// Set or clear the mirror override (keeps any other keys in sources.json).
    pub fn set_mirror_url(&self, url: Option<&str>) -> Result<(), String> {
        let path = self.cfg.models_dir.join("sources.json");
        let mut v: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        let obj = v
            .as_object_mut()
            .ok_or_else(|| "sources.json is not an object".to_string())?;
        match url.map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) if u.starts_with("http://") || u.starts_with("https://") => {
                obj.insert("hf_base_url".into(), serde_json::json!(u));
            }
            Some(_) => return Err("mirror URL must start with http:// or https://".into()),
            None => {
                obj.remove("hf_base_url");
            }
        }
        std::fs::create_dir_all(&self.cfg.models_dir).map_err(|e| e.to_string())?;
        std::fs::write(&path, v.to_string()).map_err(|e| e.to_string())
    }

    /// Point a model at a folder already on disk (`None` clears the override).
    /// Re-checks the model state immediately and reloads slots on change.
    pub fn set_model_dir(self: &Arc<Self>, id: &str, dir: Option<&str>) -> Result<(), String> {
        if models::spec(id).is_none() {
            return Err("unknown model".into());
        }
        let clean = dir.map(str::trim).filter(|d| !d.is_empty());
        if let Some(d) = clean {
            let p = std::path::Path::new(d);
            if !p.is_dir() {
                return Err(format!("folder not found: {d}"));
            }
        }
        let snapshot = {
            let mut s = self.settings.lock().unwrap();
            let entry = s.models.entry(id.to_string()).or_default();
            entry.dir = clean.map(str::to_string);
            if entry.dir.is_none() && entry.repo_url.is_none() {
                s.models.remove(id);
            }
            s.clone()
        };
        self.save_settings(&snapshot)?;
        self.after_model_change(id);
        Ok(())
    }

    /// Download a model from a user-supplied Hugging Face repo URL
    /// (`None` clears the override and uses the manifest repo).
    pub fn set_model_repo_url(
        self: &Arc<Self>,
        id: &str,
        repo_url: Option<&str>,
    ) -> Result<(), String> {
        if models::spec(id).is_none() {
            return Err("unknown model".into());
        }
        let clean = repo_url.map(str::trim).filter(|d| !d.is_empty());
        if let Some(u) = clean {
            models::parse_repo_url(u)?;
        }
        let snapshot = {
            let mut s = self.settings.lock().unwrap();
            let entry = s.models.entry(id.to_string()).or_default();
            entry.repo_url = clean.map(str::to_string);
            if entry.dir.is_none() && entry.repo_url.is_none() {
                s.models.remove(id);
            }
            s.clone()
        };
        self.save_settings(&snapshot)
    }

    /// Set or clear an external OpenAI-compatible endpoint for a role
    /// (`embed`, `rerank`, `asr`). Empty base URL clears it.
    pub fn set_external(
        self: &Arc<Self>,
        role: &str,
        base_url: Option<&str>,
        model: Option<&str>,
        api_key: Option<&str>,
    ) -> Result<(), String> {
        if !matches!(role, "embed" | "rerank" | "asr") {
            return Err("role must be embed, rerank or asr".into());
        }
        let base = base_url.map(str::trim).filter(|u| !u.is_empty());
        if let Some(u) = base {
            if !(u.starts_with("http://") || u.starts_with("https://")) {
                return Err("external URL must start with http:// or https://".into());
            }
        }
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        let snapshot = {
            let mut s = self.settings.lock().unwrap();
            if base.is_none() {
                s.external.remove(role);
            } else {
                let prev_key = s.external.get(role).and_then(|e| e.api_key.clone());
                let keep_key = api_key.map(str::trim).unwrap_or("").is_empty();
                s.external.insert(
                    role.to_string(),
                    settings::ExternalEndpoint {
                        base_url: base.map(str::to_string),
                        model: model.map(str::to_string),
                        api_key: if keep_key {
                            prev_key
                        } else {
                            api_key
                                .map(str::trim)
                                .filter(|k| !k.is_empty())
                                .map(str::to_string)
                        },
                    },
                );
            }
            s.clone()
        };
        self.save_settings(&snapshot)?;
        self.after_model_change(role);
        Ok(())
    }

    /// Unload slots and re-index after a folder / repo / endpoint change.
    fn after_model_change(self: &Arc<Self>, id: &str) {
        let key = if id == "embed-gguf" { "embed" } else { id };
        self.load_failed.lock().unwrap().remove(key);
        if key == "embed" {
            *self.embed.lock().unwrap() = ModelSlot::Unloaded;
        } else if key == "asr" {
            *self.asr.lock().unwrap() = ModelSlot::Unloaded;
        } else if key == "rerank" {
            *self.rerank.lock().unwrap() = ModelSlot::Unloaded;
        } else if key == "faces" {
            *self.faces.lock().unwrap() = ModelSlot::Unloaded;
        }
        self.backfill();
        self.backfill_faces();
        self.backfill_geo();
        self.backfill_video_frames();
    }

    /// Snapshot of settings for the Settings UI.
    pub fn settings_json(&self) -> serde_json::Value {
        let s = self.settings.lock().unwrap().clone();
        let mut models = serde_json::Map::new();
        for m in models::MODELS {
            let dir = s.custom_dir_for(m.id).map(str::to_string);
            let effective = s.model_dir_for(&self.cfg.models_dir, m.id);
            let custom = dir.is_some();
            let state = match self.model_state_of(m.id) {
                ModelState::Ready => "ready".to_string(),
                ModelState::Missing => "missing".into(),
                ModelState::Partial => "partial".into(),
                ModelState::Invalid(e) => format!("invalid: {e}"),
            };
            models.insert(
                m.id.to_string(),
                serde_json::json!({
                    "dir": dir,
                    "repo_url": s.repo_url_for(m.id),
                    "effective_dir": effective.to_string_lossy(),
                    "custom_dir": custom,
                    "state": state,
                }),
            );
        }
        let mut external = serde_json::Map::new();
        for role in ["embed", "rerank", "asr"] {
            let e = s.external.get(role);
            external.insert(
                role.to_string(),
                serde_json::json!({
                    "base_url": e.and_then(|x| x.base_url.clone()).unwrap_or_default(),
                    "model": e.and_then(|x| x.model.clone()).unwrap_or_default(),
                    "has_key": e.and_then(|x| x.api_key.as_ref()).map(|k| !k.is_empty()).unwrap_or(false),
                    "active": s.external_for(role).is_some(),
                }),
            );
        }
        serde_json::json!({
            "ok": true,
            "indexing_enabled": self.indexing_enabled(),
            "hf_base_url": self.mirror_url(),
            "hf_base_url_effective": models::sources_base(&self.cfg.models_dir),
            "hf_base_url_locked": self.mirror_locked_by_env(),
            "default_hf_base_url": "https://huggingface.co",
            "models": models,
            "external": external,
        })
    }

    /// Drop one file's index record (privacy: "forget this file"). Vectors and
    /// extracted text for the hash are removed, along with the stored face
    /// embeddings and person references copied from it; a later reindex/backfill
    /// re-adds it if the file is still in the library.
    pub fn forget(&self, hash: &str) -> bool {
        let removed = self.index.lock().unwrap().remove(hash).unwrap_or(false);
        let faces = self
            .face_store
            .lock()
            .unwrap()
            .remove_hash(hash)
            .unwrap_or_else(|e| {
                tracing::warn!("search: faces remove failed for {hash}: {e}");
                false
            });
        let geo = self
            .geo_store
            .lock()
            .unwrap()
            .remove_many(&[hash.to_string()])
            > 0;
        self.remove_frame_cache(&[hash.to_string()]);
        removed || faces || geo
    }

    /// Forget several hashes at once (bin purge / expiry); one index rewrite.
    pub fn forget_hashes(&self, hashes: &[String]) -> usize {
        if hashes.is_empty() {
            return 0;
        }
        let n = self.index.lock().unwrap().remove_many(hashes);
        let mut fs = self.face_store.lock().unwrap();
        for h in hashes {
            match fs.remove_hash(h) {
                Ok(true) => {}
                Ok(false) => {}
                Err(e) => tracing::warn!("search: faces remove failed for {h}: {e}"),
            }
        }
        drop(fs);
        self.geo_store.lock().unwrap().remove_many(hashes);
        self.remove_frame_cache(hashes);
        n
    }

    /// Drop embeddings/faces for records whose file is no longer in any live
    /// library folder (deleted while the server was down, expired bin items
    /// purged at boot, renamed accounts). Called once at startup.
    pub fn sweep_orphans(&self) -> usize {
        let live: HashSet<String> = self
            .store
            .devices_snapshot()
            .into_iter()
            .flat_map(|rec| self.store.list(&rec.slug).into_iter().map(|e| e.hash))
            .collect();
        let orphan_idx: Vec<String> = self
            .index
            .lock()
            .unwrap()
            .last_by_hash()
            .keys()
            .filter(|h| !live.contains(*h))
            .cloned()
            .collect();
        let orphan_faces: Vec<String> = self
            .face_store
            .lock()
            .unwrap()
            .faces_for_model(faces::FACE_MODEL_ID)
            .into_iter()
            .map(|r| r.hash.clone())
            .filter(|h| !live.contains(h))
            .collect();
        let orphan_geo: Vec<String> = self
            .geo_store
            .lock()
            .unwrap()
            .records()
            .map(|r| r.hash.clone())
            .filter(|h| !live.contains(h))
            .collect();
        let n = self.index.lock().unwrap().remove_many(&orphan_idx);
        {
            let mut fs = self.face_store.lock().unwrap();
            for h in &orphan_faces {
                if let Err(e) = fs.remove_hash(h) {
                    tracing::warn!("search: faces remove failed for {h}: {e}");
                }
            }
        }
        if !orphan_geo.is_empty() {
            self.geo_store.lock().unwrap().remove_many(&orphan_geo);
        }
        // Orphaned video frame cache files (not referenced by any live hash).
        if let Ok(rd) = std::fs::read_dir(self.cfg.dest.join("search").join("frames")) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let key = name.trim_end_matches(".jpg");
                if name.starts_with(".tmp-") || !live.iter().any(|h| h.starts_with(key)) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        n
    }

    // ---------- model download cancel / errors ----------
    pub fn cancel_download(&self, id: &str) -> bool {
        if !self.downloading.lock().unwrap().contains(id) {
            return false;
        }
        self.cancel_downloads.lock().unwrap().insert(id.to_string());
        true
    }

    pub fn download_error(&self, id: &str) -> Option<String> {
        self.download_errors.lock().unwrap().get(id).cloned()
    }

    pub fn download_resumed_flag(&self, id: &str) -> bool {
        self.download_resumed.lock().unwrap().contains(id)
    }

    pub fn status(&self) -> serde_json::Value {
        let (indexed, skipped, failed) = self.index.lock().unwrap().stats();
        let downloading: Vec<String> = self.downloading.lock().unwrap().iter().cloned().collect();
        let state_of = |id: &str| -> String {
            if downloading.contains(&id.to_string()) {
                return "downloading".into();
            }
            match self.model_state_of(id) {
                ModelState::Ready => "ready".into(),
                ModelState::Missing => "missing".into(),
                ModelState::Partial => "partial".into(),
                ModelState::Invalid(e) => format!("invalid: {e}"),
            }
        };
        let ext_embed = self.external_for("embed").is_some();
        let ext_rerank = self.external_for("rerank").is_some();
        let ext_asr = self.external_for("asr").is_some();
        let gguf = self.embed_backend_is_gguf();
        let embed_state = if ext_embed {
            "external".to_string()
        } else if gguf {
            state_of("embed-gguf")
        } else {
            state_of("embed")
        };
        let backend = if ext_embed {
            "external"
        } else if gguf {
            "llama.cpp"
        } else {
            "onnx"
        };
        serde_json::json!({
            "ready": embed_state == "ready" || embed_state == "external",
            "models": {
                "embed": embed_state,
                "rerank": if ext_rerank { "external".to_string() } else { state_of("rerank") },
                "asr": if ext_asr { "external".to_string() } else { state_of("asr") },
                "faces": state_of("faces"),
            },
            "embed_backend": backend,
            "external": {"embed": ext_embed, "rerank": ext_rerank, "asr": ext_asr},
            "indexed": indexed, "skipped": skipped, "failed": failed,
            "pending": self.pending.load(Ordering::SeqCst), "dim": embed::DIM,
            "indexing_enabled": self.indexing_enabled(),
        })
    }

    /// Reel theme tags for a file: up to 4 lowercased tokens from its indexed title,
    /// plus "spoken" when a transcript chunk exists. Never loads models; empty
    /// when the hash is not indexed yet.
    pub fn tags_for_hash(&self, hash: &str) -> Vec<String> {
        let idx = self.index.lock().unwrap_or_else(|e| e.into_inner());
        let rec_opt = idx.last_by_hash().get(hash);
        let place = self.geo_place_for(hash);
        if rec_opt.is_none() && place.is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Some(rec) = rec_opt {
            self.title_tags(rec, &mut out);
        }
        self.place_tags(&place, &mut out);
        out
    }

    fn title_tags(&self, rec: &IndexRecord, out: &mut Vec<String>) {
        let _ = out;
        let text = if rec.title.trim().is_empty() {
            &rec.source
        } else {
            &rec.title
        };
        // Drop a short trailing extension ("jpg", "heic") so it never becomes a theme.
        let text = match text.rsplit_once('.') {
            Some((stem, ext))
                if !stem.is_empty()
                    && ext.len() <= 5
                    && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
            {
                stem
            }
            _ => text,
        };
        // Camera / screenshot / messaging filenames (IMG_20261231_123456, PXL_..., ...)
        // and pure numbers are not themes.
        const CAMERA_TOKENS: &[&str] = &[
            "img",
            "image",
            "photo",
            "pic",
            "video",
            "vid",
            "mov",
            "mp4",
            "dsc",
            "dscn",
            "pxl",
            "screenshot",
            "screen",
            "shot",
            "mmexport",
            "wx",
            "wechat",
            "camera",
            "whatsapp",
        ];
        // Split on separators and alpha<->digit transitions so "mmexport1234" -> "mmexport","1234".
        let mut tokens: Vec<String> = Vec::new();
        let mut cur = String::new();
        let mut cur_digit = false;
        for c in text.chars() {
            if !c.is_ascii_alphanumeric() {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                continue;
            }
            let digit = c.is_ascii_digit();
            if !cur.is_empty() && digit != cur_digit {
                tokens.push(std::mem::take(&mut cur));
            }
            cur_digit = digit;
            cur.push(c.to_ascii_lowercase());
        }
        if !cur.is_empty() {
            tokens.push(cur);
        }
        for tok in tokens {
            if tok.len() < 3
                || tok.chars().all(|c| c.is_ascii_digit())
                || CAMERA_TOKENS.contains(&tok.as_str())
            {
                continue;
            }
            if !out.contains(&tok) {
                out.push(tok);
            }
            if out.len() == 4 {
                break;
            }
        }
        if rec.chunks.iter().any(|c| c.kind == "spoken") && !out.iter().any(|t| t == "spoken") {
            out.push("spoken".to_string());
        }
    }

    /// Place tags from geo metadata become reel themes ("georgia", "tbilisi").
    fn place_tags(&self, place: &Option<geo::GeoPlace>, out: &mut Vec<String>) {
        let Some(p) = place else {
            return;
        };
        if !out.contains(&p.key) && !p.key.is_empty() {
            out.push(p.key.clone());
        }
        for tag in [p.country.as_deref(), p.city.as_deref()] {
            let Some(t) = tag else { continue };
            for tok in place_tokens(t) {
                if !out.contains(&tok) {
                    out.push(tok);
                }
            }
        }
    }

    /// All place records resolved for visible photos: (hash, place).
    pub fn geo_for_hash(&self, hash: &str) -> Option<geo::GeoPlace> {
        self.geo_place_for(hash)
    }

    pub fn models_list(&self) -> Vec<serde_json::Value> {
        let total = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(2, 8);
        let _ = total;
        let downloading: Vec<String> = self.downloading.lock().unwrap().iter().cloned().collect();
        models::MODELS
            .iter()
            .map(|m| {
                let state = if downloading.contains(&m.id.to_string()) {
                    "downloading".to_string()
                } else {
                    match self.model_state_of(m.id) {
                        ModelState::Ready => "ready".into(),
                        ModelState::Missing => "missing".into(),
                        ModelState::Partial => "partial".into(),
                        ModelState::Invalid(e) => format!("invalid: {e}"),
                    }
                };
                let (dir, repo_url) = {
                    let s = self.settings.lock().unwrap();
                    (
                        s.model_dir_for(&self.cfg.models_dir, m.id).to_string_lossy().to_string(),
                        s.repo_url_for(m.id).map(str::to_string),
                    )
                };
                let custom = self.settings.lock().unwrap().custom_dir_for(m.id).is_some();
                let bytes: u64 = m.files.iter().map(|f| f.size).sum();
                serde_json::json!({
                    "id": m.id, "label": m.label, "license": m.license, "bytes": bytes, "state": state, "files": m.files.len(),
                    "error": self.download_error(m.id),
                    "resumed": self.download_resumed_flag(m.id),
                    "dir": dir, "custom_dir": custom, "repo_url": repo_url,
                })
            })
            .collect()
    }

    pub fn download_progress(&self, id: &str) -> serde_json::Value {
        let p = self.progress.lock().unwrap();
        match p.get(id) {
            Some((done, total)) => serde_json::json!({"done": done, "total": total}),
            None => serde_json::json!(null),
        }
    }

    pub fn download_model(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let spec = models::spec(id).ok_or_else(|| "unknown model".to_string())?;
        if self.downloading.lock().unwrap().contains(id) {
            return Ok(());
        }
        let (mdir, repo, revision) = {
            let s = self.settings.lock().unwrap();
            let repo_url = s.repo_url_for(id).map(str::to_string);
            let parsed = match repo_url.as_deref().map(models::parse_repo_url) {
                Some(Ok(p)) => Some(p),
                Some(Err(e)) => return Err(e),
                None => None,
            };
            let (repo, revision) = match parsed {
                Some(p) => (p.repo, p.revision),
                None => (spec.repo.to_string(), None),
            };
            (s.model_dir_for(&self.cfg.models_dir, id), repo, revision)
        };
        self.downloading.lock().unwrap().insert(id.to_string());
        self.cancel_downloads.lock().unwrap().remove(id);
        self.download_errors.lock().unwrap().remove(id);
        let base = models::sources_base(&self.cfg.models_dir);
        // A user-supplied repo URL may live on a different host than the mirror.
        let base = match self
            .settings
            .lock()
            .unwrap()
            .repo_url_for(id)
            .map(models::parse_repo_url)
        {
            Some(Ok(p)) => p.base,
            _ => base,
        };
        let engine = Arc::clone(self);
        let id_owned = id.to_string();
        let prog = Arc::clone(&self.progress);
        tokio::spawn(async move {
            let progress = Arc::clone(&prog);
            let id_p = id_owned.clone();
            let res_engine = Arc::clone(&engine);
            let id_res = id_owned.clone();
            // A leftover .part means this run may resume from an earlier attempt.
            let has_part = spec
                .files
                .iter()
                .any(|f| mdir.join(format!("{}.part", f.local)).exists());
            let result = models::download(
                &base,
                &mdir,
                spec,
                Some(repo.as_str()),
                revision.as_deref(),
                move |_i, done, total| {
                    progress.lock().unwrap().insert(id_p.clone(), (done, total));
                },
                || {
                    res_engine
                        .cancel_downloads
                        .lock()
                        .unwrap()
                        .contains(&id_res)
                },
            )
            .await;
            let cancelled = engine.cancel_downloads.lock().unwrap().contains(&id_owned);
            engine.cancel_downloads.lock().unwrap().remove(&id_owned);
            match result {
                Ok(()) => {
                    tracing::info!("search: model {id_owned} downloaded");
                    engine.download_errors.lock().unwrap().remove(&id_owned);
                    if has_part {
                        engine
                            .download_resumed
                            .lock()
                            .unwrap()
                            .insert(id_owned.clone());
                    } else {
                        engine.download_resumed.lock().unwrap().remove(&id_owned);
                    }
                }
                Err(_) if cancelled => {
                    tracing::info!("search: model {id_owned} download cancelled");
                }
                Err(e) => {
                    tracing::warn!("search: model {id_owned} download failed: {e}");
                    engine
                        .download_errors
                        .lock()
                        .unwrap()
                        .insert(id_owned.clone(), e.to_string());
                }
            }
            engine.downloading.lock().unwrap().remove(&id_owned);
            prog.lock().unwrap().remove(&id_owned);
            // Unload slots so the next call reloads the newly installed model, then backfill.
            engine.after_model_change(&id_owned);
        });
        Ok(())
    }

    pub fn remove_model(self: &Arc<Self>, id: &str) -> Result<(), String> {
        if !self.cfg.owned_models_dir {
            return Err("models folder is external; remove files manually".into());
        }
        let spec = models::spec(id).ok_or_else(|| "unknown model".to_string())?;
        if self.downloading.lock().unwrap().contains(id) {
            return Err("download in progress".into());
        }
        let (mdir, custom) = {
            let s = self.settings.lock().unwrap();
            (
                s.model_dir_for(&self.cfg.models_dir, id),
                s.custom_dir_for(id).is_some(),
            )
        };
        if custom {
            return Err(
                "this model points at a folder outside the models folder; remove it there".into(),
            );
        }
        for f in spec.files {
            let _ = std::fs::remove_file(mdir.join(f.local));
            let _ = std::fs::remove_file(mdir.join(format!("{}.part", f.local)));
        }
        let _ = std::fs::remove_dir(&mdir);
        self.after_model_change(id);
        Ok(())
    }

    pub fn reindex(&self) {
        let _ = self.index.lock().unwrap().reset();
        self.backfill();
    }
}

#[cfg(test)]
mod engine_tests {
    use super::*;

    fn rec(status: &str, source: &str, vectors: bool, model: &str) -> IndexRecord {
        IndexRecord {
            v: 1,
            hash: "h".into(),
            model: model.into(),
            title: "a.txt".into(),
            source: source.into(),
            status: status.into(),
            reason: None,
            vectors,
            chunks: vec![],
        }
    }

    #[test]
    fn place_filter_and_place_badge_on_search_results() {
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open(d.path().join("dest")).unwrap());
        let cfg = SearchConfig {
            dest: d.path().join("dest"),
            models_dir: d.path().join("models"),
            owned_models_dir: false,
        };
        let engine = SearchEngine::new(cfg, Arc::clone(&store));
        let login = store.register("geo1", "pass").unwrap();
        let mut hashes = Vec::new();
        for (i, (name, _place)) in [("trip_to_georgia.jpg", true), ("holiday_beach.jpg", false)]
            .iter()
            .enumerate()
        {
            let tmp = store.temp_path();
            let body = format!("geofile-{i}");
            std::fs::write(&tmp, body.as_bytes()).unwrap();
            let h = crate::store::sha256_hex(body.as_bytes());
            store
                .record(
                    &login.slug,
                    &tmp,
                    h.clone(),
                    name,
                    "photo",
                    "x",
                    body.len() as i64,
                    "image/jpeg",
                )
                .unwrap();
            hashes.push(h);
        }
        // Index records with a place in the chunk text for both; only the first
        // image has a geo record.
        let mk = |hash: &str, title: &str, text: &str| IndexRecord {
            v: 1,
            hash: hash.into(),
            model: embed::EMBED_MODEL_ID.into(),
            title: title.into(),
            source: "vision".into(),
            status: "indexed".into(),
            reason: None,
            vectors: false,
            chunks: vec![Chunk {
                kind: "image".into(),
                text: text.into(),
                ts: None,
                vec: None,
            }],
        };
        {
            let mut idx = engine.index.lock().unwrap();
            idx.append(&mk(
                &hashes[0],
                "trip_to_georgia.jpg",
                "trip_to_georgia.jpg — Tbilisi, Georgia (41.714, 44.840)",
            ))
            .unwrap();
            idx.append(&mk(&hashes[1], "holiday_beach.jpg", "holiday_beach.jpg"))
                .unwrap();
        }
        let place = geo::GeoPlace {
            lat: 41.7141,
            lon: 44.8403,
            city: Some("Tbilisi".into()),
            country: Some("Georgia".into()),
            cc: Some("GE".into()),
            label: "Tbilisi, Georgia".into(),
            key: "georgia".into(),
        };
        engine
            .geo_store
            .lock()
            .unwrap()
            .set(&hashes[0], Some(place))
            .unwrap();
        engine
            .geo_store
            .lock()
            .unwrap()
            .set(&hashes[1], None)
            .unwrap();
        let f = rank::Filters {
            visible: visible_hashes(&store),
            ..Default::default()
        };
        // No place filter: both match "trip" / "holiday" via lexical chunk text, and
        // the Georgian photo carries a place badge.
        let res = engine.search("tbilisi", f.clone(), 10);
        let rows = res["results"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{res}");
        assert!(rows[0]["badges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "place: Tbilisi, Georgia"));
        // Place filter restricts to the place's hashes.
        let mut g = f.clone();
        g.places = vec!["georgia".into()];
        let res = engine.search("holiday", g, 10);
        assert!(res["results"].as_array().unwrap().is_empty(), "{res}");
        let mut g2 = f.clone();
        g2.places = vec!["georgia".into()];
        let res = engine.search("tbilisi", g2, 10);
        assert_eq!(res["results"].as_array().unwrap().len(), 1, "{res}");
        // geo_places groups by key; geo_near finds the point.
        let places = engine.geo_places(&f);
        assert_eq!(places.len(), 1);
        assert_eq!(places[0]["key"], "georgia");
        assert_eq!(places[0]["count"], 1);
        assert_eq!(
            engine.geo_near(41.70, 44.80, 10.0, &f),
            vec![hashes[0].clone()]
        );
        assert!(engine.geo_near(0.0, 0.0, 10.0, &f).is_empty());
    }

    #[test]
    fn should_reindex_truth_table() {
        assert!(should_reindex(None, false, false));
        assert!(!should_reindex(
            Some(&rec("indexed", "text", true, embed::EMBED_MODEL_ID)),
            true,
            true
        ));
        assert!(should_reindex(
            Some(&rec("indexed", "text", false, embed::EMBED_MODEL_ID)),
            true,
            false
        ));
        assert!(!should_reindex(
            Some(&rec("indexed", "text", false, embed::EMBED_MODEL_ID)),
            false,
            false
        ));
        assert!(should_reindex(
            Some(&rec(
                "unavailable_model",
                "media",
                false,
                embed::EMBED_MODEL_ID
            )),
            false,
            true
        ));
        assert!(!should_reindex(
            Some(&rec(
                "unavailable_model",
                "media",
                false,
                embed::EMBED_MODEL_ID
            )),
            true,
            false
        ));
        assert!(should_reindex(
            Some(&rec("indexed", "text", true, "old-model")),
            true,
            false
        ));
        assert!(!should_reindex(
            Some(&rec("skipped", "filename", false, embed::EMBED_MODEL_ID)),
            true,
            true
        ));
    }

    #[test]
    fn backfill_queues_vectorless_records_when_embed_model_is_on_disk() {
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open(d.path().join("dest")).unwrap());
        let login = store.register("maya", "pass").unwrap();
        let cfg = SearchConfig {
            dest: d.path().join("dest"),
            models_dir: d.path().join("models"),
            owned_models_dir: false,
        };
        // Engine starts with an empty library: nothing queued at startup.
        let engine = SearchEngine::new(cfg, Arc::clone(&store));
        let tmp = store.temp_path();
        std::fs::write(&tmp, b"hello world").unwrap();
        let h = crate::store::sha256_hex(b"hello world");
        let rr = store
            .record(
                &login.slug,
                &tmp,
                h.clone(),
                "note.txt",
                "file",
                "x",
                11,
                "text/plain",
            )
            .unwrap();
        // An earlier text-only pass (no models yet) wrote a vectors:false record.
        engine
            .index
            .lock()
            .unwrap()
            .append(&chunks_to_record(
                &rr.hash,
                "note.txt",
                "text",
                &[extract::RawChunk {
                    kind: "text",
                    text: "hello world".into(),
                    ts: None,
                }],
                "indexed",
                None,
                false,
            ))
            .unwrap();
        // Models were just installed on disk: no slot is loaded yet in this process.
        engine.backfill_with(true, false);
        let mut queued = false;
        for _ in 0..50 {
            if engine.in_flight.lock().unwrap().contains(&rr.hash)
                || engine.pending.load(Ordering::SeqCst) > 0
            {
                queued = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(queued, "vectorless record must be queued for embedding");
    }

    #[test]
    fn chunks_to_record_maps_fields() {
        let raw = vec![
            extract::RawChunk {
                kind: "text",
                text: "hello".into(),
                ts: None,
            },
            extract::RawChunk {
                kind: "spoken",
                text: "said".into(),
                ts: Some([1.0, 2.0]),
            },
        ];
        let r = chunks_to_record("h1", "note.txt", "text", &raw, "indexed", None, false);
        assert_eq!(r.v, 1);
        assert_eq!(r.hash, "h1");
        assert_eq!(r.model, embed::EMBED_MODEL_ID);
        assert_eq!(r.chunks.len(), 2);
        assert_eq!(r.chunks[1].ts, Some([1.0, 2.0]));
        assert!(r.chunks.iter().all(|c| c.vec.is_none()));
        assert!(!r.vectors);
    }

    #[test]
    fn visible_hashes_excludes_deleted_files() {
        let d = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(d.path().to_path_buf()).unwrap();
        let login = store.register("alice", "pass").unwrap();
        let tmp = store.temp_path();
        std::fs::write(&tmp, b"hello").unwrap();
        let h = crate::store::sha256_hex(b"hello");
        let rr = store
            .record(
                &login.slug,
                &tmp,
                h.clone(),
                "a.txt",
                "file",
                "x",
                5,
                "text/plain",
            )
            .unwrap();
        let v = visible_hashes(&store);
        assert!(v.contains_key(&rr.hash));
        let del = store.delete_file(&login.slug, &rr.stored_as);
        if del.is_some() {
            let v = visible_hashes(&store);
            assert!(
                !v.contains_key(&rr.hash),
                "deleted file must leave visible set"
            );
        }
    }

    #[test]
    fn worker_indexes_text_without_models_and_lexical_search_finds_it() {
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open(d.path().join("dest")).unwrap());
        let login = store.register("alice", "pass").unwrap();
        let tmp = store.temp_path();
        std::fs::write(&tmp, b"hello zanzibar note").unwrap();
        let h = crate::store::sha256_hex(b"hello zanzibar note");
        let rr = store
            .record(
                &login.slug,
                &tmp,
                h.clone(),
                "note.txt",
                "file",
                "x",
                19,
                "text/plain",
            )
            .unwrap();
        let models_dir = d.path().join("models");
        let cfg = SearchConfig {
            dest: d.path().join("dest"),
            models_dir,
            owned_models_dir: false,
        };
        let engine = SearchEngine::new(cfg, Arc::clone(&store));
        engine.enqueue(&login.slug, &rr.stored_as, &rr.hash);
        let mut ok = false;
        for _ in 0..100 {
            let idx = engine.index.lock().unwrap();
            if let Some(r) = idx.last_by_hash().get(&h) {
                if r.status == "indexed" {
                    assert!(!r.vectors);
                    assert!(r.chunks.iter().any(|c| c.text.contains("zanzibar")));
                    ok = true;
                    break;
                }
            }
            drop(idx);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(ok, "worker did not index text file within 5s");
        let filters = rank::Filters {
            visible: visible_hashes(&store),
            ..Default::default()
        };
        // Without the embed model, body text extracted by the worker is still searchable.
        let res = engine.search("zanzibar", filters.clone(), 10);
        assert_eq!(
            res["results"].as_array().unwrap().len(),
            1,
            "lexical body match: {res}"
        );
        assert!(res["models_missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "embed"));
        let res = engine.search("note", filters.clone(), 10);
        assert_eq!(res["results"].as_array().unwrap().len(), 1, "{res}");
        let res = engine.search("zzqqqq", filters, 10);
        assert_eq!(res["results"].as_array().unwrap().len(), 0, "{res}");
        let st = engine.status();
        assert_eq!(st["models"]["embed"], "missing");
        assert!(
            st.get("models_dir").is_none(),
            "public status must not expose host paths"
        );
    }

    /// Indexing toggle gates enqueue, persists to settings.json, and backfills on re-enable;
    /// forget removes one hash from search results.
    #[test]
    fn indexing_toggle_and_forget() {
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open(d.path().join("dest")).unwrap());
        let login = store.register("bob", "pass").unwrap();
        let tmp = store.temp_path();
        std::fs::write(&tmp, b"hello quokka note").unwrap();
        let h = crate::store::sha256_hex(b"hello quokka note");
        let rr = store
            .record(
                &login.slug,
                &tmp,
                h.clone(),
                "note.txt",
                "file",
                "x",
                18,
                "text/plain",
            )
            .unwrap();
        let cfg = SearchConfig {
            dest: d.path().join("dest"),
            models_dir: d.path().join("models"),
            owned_models_dir: false,
        };
        // Start with indexing disabled (settings.json pre-written before the engine starts):
        // the startup backfill and explicit enqueue must both skip the file.
        let cfg0 = SearchConfig {
            dest: d.path().join("dest"),
            models_dir: d.path().join("models"),
            owned_models_dir: false,
        };
        std::fs::create_dir_all(cfg0.dest.join("search")).unwrap();
        std::fs::write(
            cfg0.dest.join("search").join("settings.json"),
            r#"{"indexing_enabled":false}"#,
        )
        .unwrap();
        let engine = SearchEngine::new(cfg0.clone(), Arc::clone(&store));
        engine.enqueue(&login.slug, &rr.stored_as, &rr.hash);
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(!engine.index.lock().unwrap().last_by_hash().contains_key(&h));
        assert_eq!(engine.status()["indexing_enabled"], false);
        // Re-enable: backfill re-queues and indexes.
        engine.set_indexing_enabled(true).unwrap();
        let mut ok = false;
        for _ in 0..100 {
            if engine
                .index
                .lock()
                .unwrap()
                .last_by_hash()
                .get(&h)
                .map(|r| r.status == "indexed")
                .unwrap_or(false)
            {
                ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(ok, "backfill did not index after re-enable");
        let filters = rank::Filters {
            visible: visible_hashes(&store),
            ..Default::default()
        };
        assert_eq!(
            engine.search("quokka", filters.clone(), 10)["results"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(engine.forget(&h));
        assert!(!engine.forget(&h));
        assert_eq!(
            engine.search("quokka", filters, 10)["results"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        // Settings persist across engine construction.
        engine.set_indexing_enabled(false).unwrap();
        let engine2 = SearchEngine::new(cfg, Arc::clone(&store));
        assert!(!engine2.indexing_enabled());
    }

    #[test]
    fn deleting_a_file_forgets_its_embeddings_and_face_embeddings() {
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open(d.path().join("dest")).unwrap());
        let login = store.register("cara", "pass").unwrap();
        let tmp = store.temp_path();
        std::fs::write(&tmp, b"photo bytes zanzibar").unwrap();
        let h = crate::store::sha256_hex(b"photo bytes zanzibar");
        let rr = store
            .record(
                &login.slug,
                &tmp,
                h.clone(),
                "zanzibar.jpg",
                "image",
                "x",
                19,
                "image/jpeg",
            )
            .unwrap();
        let cfg = SearchConfig {
            dest: d.path().join("dest"),
            models_dir: d.path().join("models"),
            owned_models_dir: false,
        };
        let engine = SearchEngine::new(cfg.clone(), Arc::clone(&store));
        // Simulate an indexed photo with an embedding chunk and a stored face.
        let mut rec = chunks_to_record(&h, "zanzibar.jpg", "vision", &[], "indexed", None, false);
        rec.chunks.push(Chunk {
            kind: "image".into(),
            text: "zanzibar.jpg".into(),
            ts: None,
            vec: Some(vec![0.1, 0.2, 0.3]),
        });
        rec.vectors = true;
        engine.index.lock().unwrap().append(&rec).unwrap();
        let mut emb = vec![0.0f32; faces::FACE_DIM];
        emb[0] = 1.0;
        engine
            .face_store
            .lock()
            .unwrap()
            .set_faces(
                &h,
                faces::FACE_MODEL_ID,
                vec![faces::RawFace {
                    bbox: [0.0, 0.0, 10.0, 10.0],
                    score: 0.9,
                    emb,
                }],
            )
            .unwrap();
        // Soft-delete to bin: the embedding record and the face embeddings go now.
        assert_eq!(
            store.delete_file(&login.slug, &rr.stored_as),
            Some(h.clone())
        );
        assert!(engine.forget(&h));
        assert!(!engine.index.lock().unwrap().last_by_hash().contains_key(&h));
        assert!(engine.face_store.lock().unwrap().get(&h).is_none());
        // Permanently deleting the bin item is idempotent after the forget.
        let bin_id = store.bin_list(None)[0]["id"].as_str().unwrap().to_string();
        assert_eq!(store.purge_bin(&bin_id), Some(h.clone()));
        assert!(!engine.forget(&h));
        // Persisted across a restart: reopened files have neither record nor faces.
        drop(engine);
        let reopened = SearchEngine::new(cfg, Arc::clone(&store));
        assert!(!reopened
            .index
            .lock()
            .unwrap()
            .last_by_hash()
            .contains_key(&h));
        assert!(reopened.face_store.lock().unwrap().get(&h).is_none());
    }

    #[test]
    fn startup_sweep_drops_embeddings_of_missing_files() {
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open(d.path().join("dest")).unwrap());
        let login = store.register("dana", "pass").unwrap();
        let tmp = store.temp_path();
        std::fs::write(&tmp, b"kept and gone zanzibar").unwrap();
        let keep = crate::store::sha256_hex(b"kept and gone zanzibar");
        let rr_keep = store
            .record(
                &login.slug,
                &tmp,
                keep.clone(),
                "keep.txt",
                "file",
                "x",
                5,
                "text/plain",
            )
            .unwrap();
        let gone = "deadbeef".to_string();
        // Seed the index with one live hash and one hash whose file is gone.
        let search_dir = d.path().join("dest").join("search");
        std::fs::create_dir_all(&search_dir).unwrap();
        let mut lines = String::new();
        for h in [&keep, &gone] {
            let rec = chunks_to_record(h, "x.txt", "text", &[], "indexed", None, false);
            lines.push_str(&serde_json::to_string(&rec).unwrap());
            lines.push('\n');
        }
        std::fs::write(search_dir.join("index.jsonl"), lines).unwrap();
        let cfg = SearchConfig {
            dest: d.path().join("dest"),
            models_dir: d.path().join("models"),
            owned_models_dir: false,
        };
        let engine = SearchEngine::new(cfg, Arc::clone(&store));
        let idx = engine.index.lock().unwrap();
        assert!(idx.last_by_hash().contains_key(&keep));
        assert!(idx.last_by_hash().contains_key(&rr_keep.hash));
        assert!(
            !idx.last_by_hash().contains_key(&gone),
            "orphan embedding must be swept at startup"
        );
    }

    #[test]
    fn tags_for_hash_tokens_dedupe_and_spoken() {
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open(d.path().join("dest")).unwrap());
        let cfg = SearchConfig {
            dest: d.path().join("dest"),
            models_dir: d.path().join("models"),
            owned_models_dir: false,
        };
        let engine = SearchEngine::new(cfg, Arc::clone(&store));
        let mk = |hash: &str, title: &str, kinds: &[&str]| IndexRecord {
            v: 1,
            hash: hash.into(),
            model: embed::EMBED_MODEL_ID.into(),
            title: title.into(),
            source: "vision".into(),
            status: "indexed".into(),
            reason: None,
            vectors: false,
            chunks: kinds
                .iter()
                .map(|k| Chunk {
                    kind: k.to_string(),
                    text: String::new(),
                    ts: None,
                    vec: None,
                })
                .collect(),
        };
        {
            let mut idx = engine.index.lock().unwrap();
            idx.append(&mk("h1", "Beach_Trip 2026.jpg", &["image"]))
                .unwrap();
            idx.append(&mk("h2", "voice note.m4a", &["spoken", "text"]))
                .unwrap();
            idx.append(&mk("h3", "", &["text"])).unwrap();
            idx.append(&mk("h4", "beach_beach_sun.jpg", &[])).unwrap();
            idx.append(&mk("h5", "a b c d e f.jpg", &[])).unwrap();
        }
        assert_eq!(engine.tags_for_hash("h1"), vec!["beach", "trip"]);
        let t2 = engine.tags_for_hash("h2");
        assert_eq!(
            t2,
            vec![
                "voice".to_string(),
                "note".to_string(),
                "spoken".to_string()
            ]
        );
        // empty title falls back to the record source
        assert_eq!(engine.tags_for_hash("h3"), vec!["vision"]);
        assert_eq!(engine.tags_for_hash("h4"), vec!["beach", "sun"]);
        // pure numbers, short tokens and camera/screenshot prefix names are dropped
        assert!(engine.tags_for_hash("h5").is_empty());
        {
            let mut idx = engine.index.lock().unwrap();
            idx.append(&mk("h6", "one two three four five six.jpg", &[]))
                .unwrap();
            idx.append(&mk("h7", "IMG_20261231_123456.jpg", &[]))
                .unwrap();
            idx.append(&mk("h8", "PXL_20261231_123456789.jpg", &[]))
                .unwrap();
            idx.append(&mk("h9", "Screenshot_20261231-123456.png", &[]))
                .unwrap();
            idx.append(&mk("h10", "mmexport1234567890.jpg", &[]))
                .unwrap();
            idx.append(&mk("h11", "beach_sunset.jpg", &[])).unwrap();
        }
        assert_eq!(
            engine.tags_for_hash("h6"),
            vec!["one", "two", "three", "four"]
        );
        for h in ["h7", "h8", "h9", "h10"] {
            assert!(engine.tags_for_hash(h).is_empty(), "{h}");
        }
        assert_eq!(engine.tags_for_hash("h11"), vec!["beach", "sunset"]);
        assert!(engine.tags_for_hash("missing").is_empty());
    }
}

#[cfg(test)]
mod skipped_visibility_tests {
    use super::*;

    #[test]
    fn gather_candidates_includes_unindexed_visible_files_by_filename() {
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open(d.path().join("dest")).unwrap());
        let login = store.register("maya", "pass").unwrap();
        let tmp = store.temp_path();
        std::fs::write(&tmp, b"heic bytes").unwrap();
        let h = crate::store::sha256_hex(b"heic bytes");
        let rr = store
            .record(
                &login.slug,
                &tmp,
                h.clone(),
                "holiday.heic",
                "camera",
                "DCIM",
                10,
                "image/heic",
            )
            .unwrap();
        let cfg = SearchConfig {
            dest: d.path().join("dest"),
            models_dir: d.path().join("models"),
            owned_models_dir: false,
        };
        let engine = SearchEngine::new(cfg, Arc::clone(&store));
        // No record in the index (skipped / not yet indexed) — must still be searchable.
        let (cands, _titles) = engine.gather_candidates(&rank::Filters::default());
        assert!(
            cands
                .iter()
                .any(|c| c.hash == rr.hash && c.title == "holiday.heic" && c.kind == "filename"),
            "unindexed visible file must be a title-only candidate: {cands:?}"
        );
    }

    #[test]
    fn title_only_candidate_is_found_by_filename_with_vectors_present() {
        // Mirrors gather_candidates for a skipped HEIC (no chunks, no vector).
        let cands = vec![rank::Candidate {
            hash: "h_heic".into(),
            title: "holiday.heic".into(),
            chunk_text: String::new(),
            kind: "filename".into(),
            ts: None,
            vec: None,
            lex_filename: true,
            category: "camera".into(),
        }];
        let mut f = rank::Filters::default();
        f.visible.insert("h_heic".into(), "maya".into());
        let qv = vec![1.0f32; embed::DIM];
        let (rows, mode) = rank::rank_candidates("holiday", &cands, Some(&qv), &f, 30);
        assert_eq!(mode, "hybrid");
        assert_eq!(
            rows.len(),
            1,
            "skipped HEIC must be found by filename in hybrid mode"
        );
        assert_eq!(rows[0].title, "holiday.heic");
    }
}

#[cfg(test)]
mod ort_env_tests {
    use super::*;

    #[test]
    #[ignore]
    fn all_three_models_load_in_one_process() {
        let dir = std::env::var("FILESERVER_TEST_MODELS").expect("FILESERVER_TEST_MODELS");
        let root = std::path::Path::new(&dir);
        let e = embed::Embedder::load(root)
            .map(|_| ())
            .map_err(|x| x.to_string());
        let r = rerank::Reranker::load(&models::model_dir(root, "rerank"))
            .map(|_| ())
            .map_err(|x| x.to_string());
        let a = asr::Asr::load(&models::model_dir(root, "asr"))
            .map(|_| ())
            .map_err(|x| x.to_string());
        assert!(e.is_ok(), "embed: {e:?}");
        assert!(r.is_ok(), "rerank: {r:?}");
        assert!(a.is_ok(), "asr: {a:?}");
    }
}
