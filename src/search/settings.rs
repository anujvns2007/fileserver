//! Persisted search settings (`<dest>/search/settings.json`): indexing toggle,
//! per-model local folder / Hugging Face repo overrides, and external
//! OpenAI-compatible inference endpoints.

use super::models;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}

/// Per-model overrides. `dir` points at a folder already on disk holding the
/// model files (instead of `<models-dir>/<model>/`); `repo_url` downloads from
/// a user-supplied Hugging Face repo URL instead of the manifest's repo.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_url: Option<String>,
}

/// External inference endpoint for one role (`embed`, `rerank`, `asr`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ExternalEndpoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchSettings {
    #[serde(default = "default_true")]
    pub indexing_enabled: bool,
    #[serde(default)]
    pub models: BTreeMap<String, ModelOverride>,
    #[serde(default)]
    pub external: BTreeMap<String, ExternalEndpoint>,
}

impl Default for SearchSettings {
    fn default() -> Self {
        SearchSettings {
            indexing_enabled: true,
            models: BTreeMap::new(),
            external: BTreeMap::new(),
        }
    }
}

/// Default model name sent to an external endpoint when the user did not set one.
pub fn default_external_model(role: &str) -> &'static str {
    match role {
        "embed" => "embeddinggemma-2",
        "rerank" => "minilm-l6",
        "asr" => "whisper-1",
        _ => "default",
    }
}

impl SearchSettings {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<SearchSettings>(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
            f.write_all(
                serde_json::to_string_pretty(self)
                    .map_err(|e| e.to_string())?
                    .as_bytes(),
            )
            .map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    /// Effective folder for a model: user override if set, else `<models-dir>/<model>/`.
    pub fn model_dir_for(&self, models_dir: &Path, id: &str) -> PathBuf {
        match self.models.get(id).and_then(|m| m.dir.as_deref()) {
            Some(d) if !d.trim().is_empty() => PathBuf::from(d.trim()),
            _ => models::model_dir(models_dir, id),
        }
    }

    pub fn custom_dir_for(&self, id: &str) -> Option<&str> {
        self.models
            .get(id)
            .and_then(|m| m.dir.as_deref())
            .map(str::trim)
            .filter(|d| !d.is_empty())
    }

    pub fn repo_url_for(&self, id: &str) -> Option<&str> {
        self.models
            .get(id)
            .and_then(|m| m.repo_url.as_deref())
            .map(str::trim)
            .filter(|d| !d.is_empty())
    }

    /// Active external endpoint for a role: (base_url, model name, api key).
    pub fn external_for(&self, role: &str) -> Option<(String, String, String)> {
        let e = self.external.get(role)?;
        let base = e.base_url.as_deref()?.trim().trim_end_matches('/');
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return None;
        }
        let model = e
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| default_external_model(role));
        let key = e.api_key.clone().unwrap_or_default();
        Some((base.to_string(), model.to_string(), key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_and_backwards_compatible_with_toggle_only_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("search/settings.json");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        // Old file with only the toggle still loads.
        std::fs::write(&p, r#"{"indexing_enabled":false}"#).unwrap();
        let s = SearchSettings::load(&p);
        assert!(!s.indexing_enabled);
        assert!(s.models.is_empty());
        // Roundtrip with overrides.
        let mut s = SearchSettings::default();
        s.models.insert(
            "embed-gguf".into(),
            ModelOverride {
                dir: Some("/models/gguf".into()),
                repo_url: Some("https://huggingface.co/org/repo".into()),
            },
        );
        s.external.insert(
            "asr".into(),
            ExternalEndpoint {
                base_url: Some("http://127.0.0.1:8080/v1/".into()),
                model: None,
                api_key: None,
            },
        );
        s.save(&p).unwrap();
        let back = SearchSettings::load(&p);
        assert_eq!(
            back.model_dir_for(Path::new("/root"), "embed-gguf"),
            PathBuf::from("/models/gguf")
        );
        assert_eq!(
            back.model_dir_for(Path::new("/root"), "rerank"),
            PathBuf::from("/root/rerank-minilm-l6")
        );
        assert_eq!(
            back.external_for("asr"),
            Some((
                "http://127.0.0.1:8080/v1".into(),
                "whisper-1".into(),
                "".into()
            ))
        );
        assert_eq!(back.external_for("embed"), None);
        assert_eq!(
            back.repo_url_for("embed-gguf"),
            Some("https://huggingface.co/org/repo")
        );
    }
}
