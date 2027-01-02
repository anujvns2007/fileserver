//! Hybrid lexical + vector fusion, filters and snippets.

use super::SearchHit;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Candidate {
    pub hash: String,
    pub title: String,
    pub chunk_text: String,
    pub kind: String,
    pub ts: Option<[f32; 2]>,
    pub vec: Option<Vec<f32>>,
    pub lex_filename: bool,
    /// Category as stored on the FileEntry (for kind filters).
    pub category: String,
}

#[derive(Debug, Clone, Default)]
pub struct Filters {
    /// Account slug filter (empty = all accounts, one entry per selected user).
    pub devices: Vec<String>,
    /// Selected kinds (empty = all): photos|videos|documents|audio; any match counts.
    pub kinds: Vec<String>,
    /// Selected place keys (empty = no place filter); the engine resolves these
    /// against the geo store and passes allowed hashes in `geo_hashes`.
    pub places: Vec<String>,
    /// Hashes allowed by the place filter when `places` is non-empty.
    pub geo_hashes: std::collections::HashSet<String>,
    /// Hashes visible to the caller (store list minus bin), keyed by hash -> owner slug.
    pub visible: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct Scored {
    pub hash: String,
    pub title: String,
    /// Text of the winning chunk (used as the reranker passage).
    pub chunk_text: String,
    pub snippet: String,
    pub chunk_ts: Option<[f32; 2]>,
    pub badges: Vec<String>,
    pub score: f32,
    pub kind: String,
    pub category: String,
}

pub const WEIGHT_COS: f32 = 0.65;
pub const WEIGHT_LEX: f32 = 0.35;
pub const TOP_CANDIDATES: usize = 30;

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Normalized lexical score in [0,1]. Filename match counts 1.0, body match 0.5 per term.
pub fn lexical_score(query: &str, title: &str, text: &str) -> f32 {
    let terms: Vec<String> = query
        .to_lowercase()
        .split_whitespace()
        .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if terms.is_empty() {
        return 0.0;
    }
    let title_l = title.to_lowercase();
    let text_l = text.to_lowercase();
    let mut sum = 0f32;
    for t in &terms {
        let in_title = title_l.contains(t);
        let in_text = text_l.contains(t);
        sum += if in_title {
            1.0
        } else if in_text {
            0.5
        } else {
            0.0
        };
    }
    sum / terms.len() as f32
}

/// True when the entry belongs to the requested kind. Empty/unknown kind = all.
pub fn kind_matches(kind: &str, category: &str, mime: &str, name: &str) -> bool {
    let k = kind.trim().to_lowercase();
    if k.is_empty() || k == "all" {
        return true;
    }
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    let is_audio = category.eq_ignore_ascii_case("audio")
        || mime.starts_with("audio/")
        || matches!(
            ext.as_str(),
            "mp3" | "m4a" | "aac" | "wav" | "flac" | "ogg" | "oga" | "opus" | "aiff" | "aif"
        );
    let is_video = category.eq_ignore_ascii_case("video")
        || mime.starts_with("video/")
        || matches!(ext.as_str(), "mp4" | "m4v" | "mov" | "webm" | "mkv");
    let is_photo = category.eq_ignore_ascii_case("photo")
        || category.eq_ignore_ascii_case("camera")
        || category.eq_ignore_ascii_case("image")
        || mime.starts_with("image/")
        || matches!(
            ext.as_str(),
            "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "heic" | "heif"
        );
    match k.as_str() {
        "photos" | "photo" | "images" | "image" => is_photo,
        "videos" | "video" => is_video,
        "audio" => is_audio,
        "documents" | "document" | "docs" | "pdfs" => !is_photo && !is_video,
        _ => true,
    }
}

pub fn derive_badges(kind: &str) -> Vec<String> {
    match kind {
        "image" => vec!["in photo".into()],
        "frame" => vec!["in video".into()],
        "place" => vec!["location".into()],
        "spoken" => vec!["spoken words".into()],
        "text" => vec!["in document".into()],
        _ => vec![],
    }
}

/// Snippet ≤160 chars centered on the first matched term (char-boundary safe).
pub fn snippet(text: &str, query: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 160 {
        return text.trim().to_string();
    }
    let lower = text.to_lowercase();
    let first_term = query
        .to_lowercase()
        .split_whitespace()
        .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .find(|t| !t.is_empty());
    let mut start_char = 0usize;
    if let Some(term) = first_term {
        if let Some(byte_pos) = lower.find(&term) {
            let char_pos = lower[..byte_pos].chars().count();
            start_char = char_pos.saturating_sub(60);
        }
    }
    let end_char = (start_char + 160).min(chars.len());
    let mut out: String = chars[start_char..end_char].iter().collect();
    out = out.trim().to_string();
    if start_char > 0 {
        out = format!("…{out}");
    }
    if end_char < chars.len() {
        out.push('…');
    }
    out
}

/// Rank candidates: best chunk per hash, apply filters, fuse cosine + lexical, keep top N.
/// `query_vec` is None when the embed model is not ready (lexical/filename modes).
pub fn rank_candidates(
    query: &str,
    candidates: &[Candidate],
    query_vec: Option<&[f32]>,
    filters: &Filters,
    top: usize,
) -> (Vec<Scored>, &'static str) {
    let literal = query.trim().to_lowercase();
    // Best chunk per hash.
    let mut best: HashMap<&str, (f32, &Candidate)> = HashMap::new();
    for c in candidates {
        if !filters.visible.contains_key(&c.hash) {
            continue;
        }
        if !filters.devices.is_empty()
            && !filters
                .devices
                .iter()
                .any(|d| filters.visible.get(&c.hash) == Some(d))
        {
            continue;
        }
        if !filters.kinds.is_empty() {
            // kind filter applied by caller-provided candidate.category/mime via title heuristic
            let mime = "";
            if !filters
                .kinds
                .iter()
                .any(|k| kind_matches(k, &c.category, mime, &c.title))
            {
                continue;
            }
        }
        if !filters.places.is_empty() && !filters.geo_hashes.contains(&c.hash) {
            continue;
        }
        let lex = lexical_score(query, &c.title, &c.chunk_text);
        let cos = match (query_vec, c.vec.as_deref()) {
            (Some(qv), Some(v)) if qv.len() == v.len() => cosine(qv, v),
            _ => 0.0,
        };
        let score = if query_vec.is_some() && c.vec.is_some() {
            WEIGHT_COS * cos + WEIGHT_LEX * lex
        } else {
            lex
        };
        let e = best.entry(c.hash.as_str()).or_insert((f32::MIN, c));
        if score > e.0 {
            *e = (score, c);
        }
    }
    let mut rows: Vec<Scored> = best
        .into_values()
        .filter(|(score, _)| *score > 0.0)
        .map(|(score, c)| Scored {
            hash: c.hash.clone(),
            title: c.title.clone(),
            chunk_text: c.chunk_text.clone(),
            snippet: snippet(&c.chunk_text, query),
            chunk_ts: c.ts,
            badges: derive_badges(&c.kind),
            score,
            kind: c.kind.clone(),
            category: c.category.clone(),
        })
        .collect();
    rows.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    rows.truncate(top);

    let mode = if query_vec.is_some() && rows.iter().any(|r| r.score > WEIGHT_LEX) {
        // Some candidate actually carried a vector and matched semantically.
        "hybrid"
    } else if !literal.contains(' ') {
        "filename"
    } else {
        "lexical"
    };
    (rows, mode)
}

/// Filename-only fallback when no models are installed: literal substring on visible filenames.
pub fn filename_only(
    query: &str,
    visible: &HashMap<String, String>,
    titles: &[(String, String, String)],
    filters: &Filters,
    top: usize,
) -> Vec<SearchHit> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<SearchHit> = titles
        .iter()
        .filter(|(hash, _title, category)| {
            let Some(owner) = visible.get(hash) else {
                return false;
            };
            if !filters.devices.is_empty() && !filters.devices.iter().any(|d| d == owner) {
                return false;
            }
            if !filters.kinds.is_empty()
                && !filters
                    .kinds
                    .iter()
                    .any(|k| kind_matches(k, category, "", _title))
            {
                return false;
            }
            if !filters.places.is_empty() && !filters.geo_hashes.contains(hash) {
                return false;
            }
            _title.to_lowercase().contains(&q)
        })
        .take(top)
        .map(|(hash, title, _)| SearchHit {
            hash: hash.clone(),
            title: title.clone(),
            snippet: title.clone(),
            chunk_ts: None,
            badges: vec!["file name".into()],
            score: 1.0,
        })
        .collect();
    out.sort_by(|a, b| a.title.cmp(&b.title));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(hash: &str, title: &str, text: &str, kind: &str, vec: Option<Vec<f32>>) -> Candidate {
        Candidate {
            hash: hash.into(),
            title: title.into(),
            chunk_text: text.into(),
            kind: kind.into(),
            ts: None,
            vec,
            lex_filename: false,
            category: "file".into(),
        }
    }

    fn visible(hash: &str) -> HashMap<String, String> {
        let mut m = HashMap::new();
        m.insert(hash.to_string(), "alice".to_string());
        m
    }

    #[test]
    fn lexical_term_match_weights_filename_over_text() {
        assert!(
            lexical_score("beach", "beach.jpg", "") > lexical_score("beach", "a.jpg", "the beach")
        );
        assert_eq!(lexical_score("beach", "a.jpg", "nothing"), 0.0);
        assert_eq!(
            lexical_score("beach sunset", "beach.jpg", "at sunset"),
            0.75
        );
    }

    #[test]
    fn fusion_prefers_cosine_when_lex_is_zero() {
        let qv = vec![1.0, 0.0];
        let cands = vec![
            c("h1", "a.jpg", "nothing", "image", Some(vec![1.0, 0.0])),
            c("h2", "b.jpg", "nothing", "image", Some(vec![0.0, 1.0])),
        ];
        let mut f = Filters::default();
        f.visible = visible("h1");
        f.visible.extend(visible("h2"));
        let (rows, mode) = rank_candidates("zebra", &cands, Some(&qv), &f, 30);
        assert_eq!(mode, "hybrid");
        assert_eq!(rows[0].hash, "h1");
        assert!((rows[0].score - 0.65).abs() < 1e-5);
    }

    #[test]
    fn unknown_or_empty_kind_is_all_and_audio_maps_to_audio() {
        assert!(kind_matches("", "file", "", "a.bin"));
        assert!(kind_matches("all", "file", "", "a.bin"));
        assert!(kind_matches("bogus", "file", "", "a.bin"));
        assert!(kind_matches("audio", "file", "audio/mpeg", "song.mp3"));
        assert!(kind_matches("documents", "audio", "audio/mpeg", "song.mp3"));
        assert!(kind_matches(
            "documents",
            "file",
            "application/pdf",
            "a.pdf"
        ));
        assert!(kind_matches("photos", "camera", "image/jpeg", "x.heic"));
        assert!(kind_matches("videos", "video", "video/mp4", "v.mp4"));
        assert!(!kind_matches("videos", "camera", "image/jpeg", "x.jpg"));
    }

    #[test]
    fn bin_or_not_visible_hashes_are_dropped() {
        let cands = vec![
            c("h1", "beach.jpg", "", "image", None),
            c("h2", "beach2.jpg", "", "image", None),
        ];
        let mut cands_with_audio = cands.clone();
        cands_with_audio.push(c("h3", "beach.mp3", "", "spoken", None));
        let mut f = Filters::default();
        f.visible = visible("h1");
        // h2 not visible (in bin) -> dropped
        let (rows, _) = rank_candidates("beach", &cands, None, &f, 30);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].hash, "h1");
        // audio kind filters to audio only
        f.visible.insert("h2".into(), "alice".into());
        f.visible.insert("h3".into(), "alice".into());
        f.kinds = vec!["audio".into()];
        let (rows, _) = rank_candidates("beach", &cands_with_audio, None, &f, 30);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].hash, "h3");
    }

    #[test]
    fn filename_only_mode_uses_literal_substring() {
        let titles = vec![
            (
                "h1".to_string(),
                "beach_sunset.jpg".to_string(),
                "camera".to_string(),
            ),
            ("h2".to_string(), "tax.pdf".to_string(), "file".to_string()),
        ];
        let mut f = Filters::default();
        f.visible = visible("h1");
        f.visible.insert("h2".into(), "alice".into());
        let hits = filename_only("beach", &f.visible, &titles, &f, 30);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "beach_sunset.jpg");
        let (rows, mode) = rank_candidates(
            "beach_sunset",
            &[c("h1", "beach_sunset.jpg", "", "image", None)],
            None,
            &f,
            30,
        );
        assert_eq!(mode, "filename");
        assert_eq!(rows[0].hash, "h1");
    }

    #[test]
    fn snippet_is_bounded_and_centered() {
        let long = format!("{}needle{}", "a ".repeat(200), " b".repeat(200));
        let s = snippet(&long, "needle");
        assert!(s.chars().count() <= 162, "{}", s.chars().count());
        assert!(s.contains("needle"));
    }

    #[test]
    fn device_filter_restricts_to_owner() {
        let cands = vec![c("h1", "beach.jpg", "", "image", None)];
        let mut f = Filters::default();
        f.visible = visible("h1"); // owner alice
        f.devices = vec!["bob".into()];
        let (rows, _) = rank_candidates("beach", &cands, None, &f, 30);
        assert!(rows.is_empty());
        f.devices = vec!["alice".into()];
        let (rows, _) = rank_candidates("beach", &cands, None, &f, 30);
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn multi_select_kind_and_device_filters() {
        let mut jpg = c("h1", "beach.jpg", "", "image", None);
        jpg.category = "photo".into();
        let mut doc = c("h2", "beach.pdf", "", "text", None);
        doc.category = "document".into();
        let mp4 = c("h3", "beach.mp4", "", "video", None);
        let cands = vec![jpg, doc, mp4];
        let mut f = Filters::default();
        f.visible.insert("h1".into(), "alice".into());
        f.visible.insert("h2".into(), "bob".into());
        f.visible.insert("h3".into(), "carol".into());
        // Multiple kinds: photos + documents match jpg and pdf, not the video.
        f.kinds = vec!["photos".into(), "documents".into()];
        let (rows, _) = rank_candidates("beach", &cands, None, &f, 30);
        let mut got: Vec<String> = rows.iter().map(|r| r.hash.clone()).collect();
        got.sort();
        assert_eq!(got, vec!["h1", "h2"]);
        // Multiple users: alice + bob match both, carol is excluded.
        f.kinds.clear();
        f.devices = vec!["alice".into(), "bob".into()];
        let (rows, _) = rank_candidates("beach", &cands, None, &f, 30);
        let mut got: Vec<String> = rows.iter().map(|r| r.hash.clone()).collect();
        got.sort();
        assert_eq!(got, vec!["h1", "h2"]);
    }
}
