//! Reels music: catalogue loading, mood suggestions, uploaded-audio choices and
//! the server-side track download cache.

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::ReelsConfig;
use crate::store::{sha256_hex, Store};

const CATALOGUE_TIMEOUT: Duration = Duration::from_secs(5);
const CATALOGUE_MAX_BYTES: u64 = 8 * 1024 * 1024;
const CACHE_TTL_SECS: u64 = 24 * 3600;
const AUDIO_TIMEOUT: Duration = Duration::from_secs(60);
const AUDIO_MAX_BYTES: u64 = 15 * 1024 * 1024;
const AUDIO_EXTS: [&str; 6] = ["mp3", "m4a", "wav", "ogg", "flac", "aac"];
const DOWNLOAD_EXTS: [&str; 4] = ["mp3", "m4a", "wav", "ogg"];
const AUDIO_JSON: &str = "audio.json";
/// Wikimedia uploads reject requests with an empty User-Agent.
const HTTP_UA: &str = "PhotoSync/0.1 (https://github.com/anujvns2007/fileserver)";

/// Serialises `audio.json` read-modify-writes within the process.
static AUDIO_JSON_LOCK: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
struct CatalogueFile {
    #[serde(default)]
    tracks: Vec<Track>,
    #[serde(default)]
    updated_at: String,
}

#[derive(Serialize, Deserialize)]
struct CatalogueCache {
    fetched_at_unix: u64,
    tracks: Vec<Track>,
}

#[derive(Serialize, Deserialize, Clone)]
struct AudioRecord {
    title: String,
    artist: String,
    source_url: String,
    license: String,
    sha_file: String,
    downloaded_at: String,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Track {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub duration: Option<f32>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// `hindi`, `bhojpuri`, `english` (or empty) for the music player's language filter.
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub source: String,
    /// Audio quality label from the catalogue, e.g. `320 kbps MP3`.
    #[serde(default)]
    pub quality: String,
    /// Film / album when known.
    #[serde(default)]
    pub album: String,
    /// Original archive.org item page (attribution).
    #[serde(default)]
    pub source_page: String,
    /// Baseline popularity from the catalogue (archive.org download stats).
    #[serde(default)]
    pub popularity: i64,
}

#[derive(Clone, Debug)]
pub struct AudioChoice {
    pub sha: String,
    pub name: String,
    pub stored_as: String,
    pub device: String,
}

fn is_remote_url(u: &str) -> bool {
    let l = u.to_ascii_lowercase();
    l.starts_with("http://") || l.starts_with("https://")
}

/// Usable tracks (`url` non-empty, `id` non-empty) from a parsed catalogue.
fn usable_tracks(tracks: Vec<Track>, source: &str) -> Vec<Track> {
    tracks
        .into_iter()
        .filter(|t| !t.url.trim().is_empty() && !t.id.trim().is_empty())
        .map(|mut t| {
            t.source = source.to_string();
            t
        })
        .collect()
}

/// Parsed bundled catalogue cached by file path + mtime so the 7.5k-track JSON
/// is not re-read and re-parsed on every API request. A refreshed file (newer
/// mtime) is picked up on the next call; `updated_at` is parsed too.
type BundledCacheEntry = (
    std::path::PathBuf,
    std::time::SystemTime,
    Vec<Track>,
    Option<String>,
);
static BUNDLED_CACHE: Mutex<Option<BundledCacheEntry>> = Mutex::new(None);

fn read_catalogue_file_cached(path: &Path) -> (Vec<Track>, Option<String>) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (Vec::new(), None);
    };
    let Ok(mtime) = meta.modified() else {
        return (Vec::new(), None);
    };
    {
        let guard = BUNDLED_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((p, t, tracks, updated)) = guard.as_ref() {
            if p == path && *t == mtime {
                return (tracks.clone(), updated.clone());
            }
        }
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return (Vec::new(), None);
    };
    match serde_json::from_str::<CatalogueFile>(&text) {
        Ok(f) => {
            let updated = (!f.updated_at.trim().is_empty()).then_some(f.updated_at.clone());
            let tracks = usable_tracks(f.tracks, "bundled");
            let mut guard = BUNDLED_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some((path.to_path_buf(), mtime, tracks.clone(), updated.clone()));
            (tracks, updated)
        }
        Err(e) => {
            eprintln!("reels: ignoring invalid catalogue {}: {e}", path.display());
            (Vec::new(), None)
        }
    }
}

fn fetch_remote_catalogue(url: &str) -> Result<Vec<Track>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(CATALOGUE_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client.get(url).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let mut buf = Vec::new();
    resp.take(CATALOGUE_MAX_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > CATALOGUE_MAX_BYTES {
        return Err("too large".into());
    }
    let f: CatalogueFile =
        serde_json::from_slice(&buf).map_err(|e| format!("invalid json: {e}"))?;
    Ok(usable_tracks(f.tracks, "catalogue"))
}

fn read_cache(path: &Path) -> Option<CatalogueCache> {
    let text = std::fs::read_to_string(path).ok()?;
    let c: CatalogueCache = serde_json::from_str(&text).ok()?;
    let now = now_unix();
    (now >= c.fetched_at_unix && now - c.fetched_at_unix < CACHE_TTL_SECS).then_some(c)
}

fn write_cache(path: &Path, tracks: &[Track]) {
    let cache = CatalogueCache {
        fetched_at_unix: now_unix(),
        tracks: tracks.to_vec(),
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(body) = serde_json::to_string_pretty(&cache) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

pub fn load_catalogue(assets_dir: &Path, reels_dir: &Path, cfg: &ReelsConfig) -> Vec<Track> {
    let mut out = read_catalogue_file_cached(&assets_dir.join("reels-music.json")).0;
    if !cfg.allow_online_music || cfg.music_sources.is_empty() {
        return out;
    }
    let cache_path = reels_dir.join("catalogue-cache.json");
    // shortcut: cache keyed by age only, so changing music_sources keeps the old
    // remote list for up to 24 h; store the source list in the cache if that matters.
    let mut remote = match read_cache(&cache_path) {
        Some(c) => c.tracks,
        None => {
            let mut fetched = Vec::new();
            let mut any_ok = false;
            for url in &cfg.music_sources {
                let url = url.trim();
                if !is_remote_url(url) {
                    eprintln!("reels: skipping non-http music source {url:?}");
                    continue;
                }
                match fetch_remote_catalogue(url) {
                    Ok(tracks) => {
                        any_ok = true;
                        fetched.extend(tracks);
                    }
                    Err(e) => eprintln!("reels: music source {url} skipped: {e}"),
                }
            }
            // Only cache a successful fetch, so a transient outage doesn't hide the
            // catalogue for 24 h.
            if any_ok {
                write_cache(&cache_path, &fetched);
            }
            fetched
        }
    };
    let mut seen: HashSet<String> = out.iter().map(|t| t.id.clone()).collect();
    remote.retain(|t| seen.insert(t.id.clone()));
    out.extend(remote);
    out
}

pub fn suggest(tracks: &[Track], mood: Option<&str>, today: &str) -> Vec<Track> {
    suggest_with(tracks, mood, None, today)
}

/// Like [`suggest`], with an optional language filter (`hindi`/`bhojpuri`/
/// `english`; `None` or empty = all). Mood and language are ANDed when both
/// are given; an unknown value falls back to the unfiltered list.
pub fn suggest_with(
    tracks: &[Track],
    mood: Option<&str>,
    lang: Option<&str>,
    today: &str,
) -> Vec<Track> {
    if tracks.is_empty() {
        return Vec::new();
    }
    let mood = mood
        .map(|m| m.trim().to_lowercase())
        .filter(|m| !m.is_empty());
    let lang = lang
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty());
    let mut list: Vec<Track> = tracks.to_vec();
    if let Some(l) = &lang {
        let filtered: Vec<Track> = list
            .iter()
            .filter(|t| t.lang.trim().eq_ignore_ascii_case(l))
            .cloned()
            .collect();
        if !filtered.is_empty() {
            list = filtered;
        }
    }
    if let Some(m) = &mood {
        let filtered: Vec<Track> = list
            .iter()
            .filter(|t| t.tags.iter().any(|tag| tag.trim().eq_ignore_ascii_case(m)))
            .cloned()
            .collect();
        if !filtered.is_empty() {
            list = filtered;
        }
    }
    let digest = Sha256::digest(today.as_bytes());
    let h = u64::from_be_bytes(digest[..8].try_into().unwrap_or_default());
    let rot = (h % list.len() as u64) as usize;
    list.rotate_left(rot);
    list
}

/// Filter the catalogue by free-text query (title, artist, album, tags) and
/// language. Both are case-insensitive; empty/`all` means no filter. Unlike
/// `suggest_with`, an unknown language yields an empty list (search semantics).
pub fn filter_tracks(tracks: &[Track], q: Option<&str>, lang: Option<&str>) -> Vec<Track> {
    let q = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let lang = lang
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    tracks
        .iter()
        .filter(|t| {
            lang.as_deref()
                .map(|l| t.lang.trim().eq_ignore_ascii_case(l))
                .unwrap_or(true)
        })
        .filter(|t| {
            q.as_deref()
                .map(|needle| {
                    t.title.to_lowercase().contains(needle)
                        || t.artist.to_lowercase().contains(needle)
                        || t.album.to_lowercase().contains(needle)
                        || t.tags.iter().any(|tag| tag.to_lowercase().contains(needle))
                })
                .unwrap_or(true)
        })
        .cloned()
        .collect()
}

/// Sort order for the music list: catalogue order (`newest`/default), or by
/// popularity (baseline archive.org stats + this account's plays) or title.
pub fn sort_tracks(
    tracks: &mut [Track],
    sort: Option<&str>,
    plays: &std::collections::HashMap<String, i64>,
) {
    let key = sort.map(|s| s.trim().to_lowercase()).unwrap_or_default();
    match key.as_str() {
        "popular" | "top" => tracks.sort_by(|a, b| {
            let pa = a.popularity + plays.get(&a.id).copied().unwrap_or(0) * 1000;
            let pb = b.popularity + plays.get(&b.id).copied().unwrap_or(0) * 1000;
            pb.cmp(&pa).then_with(|| a.title.cmp(&b.title))
        }),
        "title" | "az" => tracks.sort_by(|a, b| {
            a.title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| a.artist.cmp(&b.artist))
        }),
        _ => {}
    }
}

/// Curated, always-playable playlists derived from the catalogue tags: popular
/// Hindi film hits, romantic, party, Bhojpuri hits and English classics.
pub fn curated_playlists(
    tracks: &[Track],
    plays: &std::collections::HashMap<String, i64>,
) -> Vec<(&'static str, &'static str, Vec<Track>)> {
    let pick = |lang: &str, tag: &str, n: usize| -> Vec<Track> {
        let mut v: Vec<Track> = tracks
            .iter()
            .filter(|t| {
                (lang.is_empty() || t.lang.eq_ignore_ascii_case(lang))
                    && (tag.is_empty() || t.tags.iter().any(|x| x.eq_ignore_ascii_case(tag)))
            })
            .cloned()
            .collect();
        sort_tracks(&mut v, Some("popular"), plays);
        v.truncate(n);
        v
    };
    // Top Hits mixes the three languages round-robin (each popularity-sorted),
    // since archive.org download stats are per collection and one collection
    // would otherwise dominate the top of the list.
    let mut mixed: Vec<Track> = Vec::new();
    let langs = ["hindi", "english", "bhojpuri"];
    let per_lang: Vec<Vec<Track>> = langs.iter().map(|l| pick(l, "", 50)).collect();
    let max_len = per_lang.iter().map(|v| v.len()).max().unwrap_or(0);
    for i in 0..max_len {
        for v in &per_lang {
            if let Some(t) = v.get(i) {
                mixed.push(t.clone());
                if mixed.len() >= 60 {
                    break;
                }
            }
        }
        if mixed.len() >= 60 {
            break;
        }
    }
    vec![
        ("top-hits", "Top Hits", mixed),
        ("hindi-hits", "Bollywood Hits", pick("hindi", "", 50)),
        ("romantic", "Romantic", pick("", "romantic", 40)),
        ("party", "Party Mix", pick("", "party", 40)),
        ("bhojpuri", "Bhojpuri Hits", pick("bhojpuri", "", 40)),
        ("english", "English Classics", pick("english", "", 40)),
    ]
    .into_iter()
    .filter(|(_, _, v)| !v.is_empty())
    .collect()
}

static PLAYS_LOCK: Mutex<()> = Mutex::new(());

fn plays_path(reels_dir: &Path) -> std::path::PathBuf {
    reels_dir.join("music-plays.json")
}

/// Per-account play counts (`{ "<slug>": { "<track_id>": count } }`).
pub fn play_counts(reels_dir: &Path, account: &str) -> std::collections::HashMap<String, i64> {
    let all: std::collections::HashMap<String, std::collections::HashMap<String, i64>> =
        std::fs::read_to_string(plays_path(reels_dir))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
    all.get(account).cloned().unwrap_or_default()
}

/// Record one play of `track_id` by `account` and return the new count.
pub fn record_play(reels_dir: &Path, account: &str, track_id: &str) -> Result<i64, String> {
    let _guard = PLAYS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all: std::collections::HashMap<String, std::collections::HashMap<String, i64>> =
        std::fs::read_to_string(plays_path(reels_dir))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
    let entry = all
        .entry(account.to_string())
        .or_default()
        .entry(track_id.to_string())
        .or_insert(0);
    *entry += 1;
    let count = *entry;
    let body = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    let tmp_name = format!(".tmp-{}-plays", std::process::id());
    write_atomic(
        reels_dir,
        &tmp_name,
        &plays_path(reels_dir),
        body.as_bytes(),
    )
    .map_err(|e| format!("write failed: {e}"))?;
    Ok(count)
}

/// The bundled catalogue's `updated_at` stamp (when `scripts/scrape-music.py` last ran).
pub fn catalogue_updated_at(assets_dir: &Path) -> Option<String> {
    read_catalogue_file_cached(&assets_dir.join("reels-music.json")).1
}

// ---- user playlists ---------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UserPlaylist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub track_ids: Vec<String>,
    #[serde(default)]
    pub updated_at: String,
}

type PlaylistMap = std::collections::HashMap<String, Vec<UserPlaylist>>;

fn playlists_path(reels_dir: &Path) -> std::path::PathBuf {
    reels_dir.join("music-playlists.json")
}

fn read_playlists(reels_dir: &Path) -> PlaylistMap {
    std::fs::read_to_string(playlists_path(reels_dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_playlists(reels_dir: &Path, map: &PlaylistMap) -> Result<(), String> {
    let body = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    let tmp_name = format!(".tmp-{}-playlists", std::process::id());
    write_atomic(
        reels_dir,
        &tmp_name,
        &playlists_path(reels_dir),
        body.as_bytes(),
    )
    .map_err(|e| format!("write failed: {e}"))
}

/// This account's playlists.
pub fn list_playlists(reels_dir: &Path, account: &str) -> Vec<UserPlaylist> {
    read_playlists(reels_dir)
        .remove(account)
        .unwrap_or_default()
}

/// Create or replace a playlist (`id` empty = new). Track ids are kept as given
/// (max 500); the API resolves them against the catalogue when serving.
pub fn save_playlist(
    reels_dir: &Path,
    account: &str,
    id: &str,
    name: &str,
    track_ids: &[String],
) -> Result<UserPlaylist, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("name required".into());
    }
    let name: String = name.chars().take(80).collect();
    let _guard = PLAYS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = read_playlists(reels_dir);
    let list = map.entry(account.to_string()).or_default();
    let mut ids: Vec<String> = Vec::new();
    for t in track_ids {
        let t = t.trim();
        if !t.is_empty() && !ids.iter().any(|x| x == t) {
            ids.push(t.to_string());
        }
    }
    ids.truncate(500);
    let now = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let pl = if id.is_empty() {
        let new_id = format!("pl-{:x}", now_unix() ^ (name.len() as u64 * 2654435761));
        let pl = UserPlaylist {
            id: new_id.clone(),
            name: name.to_string(),
            track_ids: ids,
            updated_at: now,
        };
        list.push(pl.clone());
        pl
    } else {
        let Some(existing) = list.iter_mut().find(|p| p.id == id) else {
            return Err("not found".into());
        };
        existing.name = name.to_string();
        existing.track_ids = ids;
        existing.updated_at = now;
        existing.clone()
    };
    write_playlists(reels_dir, &map)?;
    Ok(pl)
}

pub fn delete_playlist(reels_dir: &Path, account: &str, id: &str) -> bool {
    let _guard = PLAYS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = read_playlists(reels_dir);
    let Some(list) = map.get_mut(account) else {
        return false;
    };
    let before = list.len();
    list.retain(|p| p.id != id);
    let removed = list.len() != before;
    if removed {
        let _ = write_playlists(reels_dir, &map);
    }
    removed
}

fn is_audio_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    AUDIO_EXTS.contains(&ext)
}

pub fn available_audio(store: &Store) -> Vec<AudioChoice> {
    let mut out = Vec::new();
    for dev in store.devices_snapshot() {
        for e in store.list(&dev.slug) {
            if e.duplicate_of.is_some() {
                continue;
            }
            if e.mime.to_ascii_lowercase().starts_with("audio/") || is_audio_name(&e.name) {
                out.push(AudioChoice {
                    sha: e.hash,
                    name: e.name,
                    stored_as: e.stored_as,
                    device: dev.slug.clone(),
                });
            }
        }
    }
    out.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.device.cmp(&b.device))
            .then_with(|| a.stored_as.cmp(&b.stored_as))
    });
    out
}

/// Last path segment of `url` (the path itself must end with a file name),
/// lowercased extension, other chars reduced to `_`.
fn download_name(url: &url::Url) -> Option<String> {
    let seg = url.path_segments()?.next_back().filter(|s| !s.is_empty())?;
    let mut name: String = seg
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let (stem, ext) = name.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    let stem = stem.trim_matches('.');
    if stem.is_empty() {
        return None;
    }
    name = format!("{}.{}", stem.chars().take(80).collect::<String>(), ext);
    Some(name)
}

fn audio_json_path(audio_dir: &Path) -> std::path::PathBuf {
    audio_dir.join(AUDIO_JSON)
}

fn read_audio_index(audio_dir: &Path) -> std::collections::HashMap<String, AudioRecord> {
    std::fs::read_to_string(audio_json_path(audio_dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_atomic(dir: &Path, tmp_name: &str, dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(tmp_name);
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, dest) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Validate a catalogue track's URL and derive the cached file name.
/// Returns `(url, file_name)` for an http(s) URL pointing at an allowed audio file.
pub fn source_target(track: &Track) -> Result<(String, String), String> {
    let url = track.url.trim();
    if !is_remote_url(url) {
        return Err("only http(s) URLs are allowed".into());
    }
    let parsed = url::Url::parse(url).map_err(|e| format!("invalid http URL: {e}"))?;
    let name = download_name(&parsed)
        .ok_or_else(|| "unsupported audio extension (need mp3/m4a/wav/ogg)".to_string())?;
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if !DOWNLOAD_EXTS.contains(&ext) {
        return Err(format!(
            "unsupported audio extension '.{ext}' (need mp3/m4a/wav/ogg)"
        ));
    }
    Ok((url.to_string(), name))
}

/// Friendly attachment filename for a catalogue track: `<Title> - <Artist>.<ext>`
/// (the cached `<sha12>_<name>` is an implementation detail).
pub fn friendly_name(track: &Track, fallback_name: &str) -> String {
    let clean = |s: &str| -> String {
        s.trim()
            .chars()
            .map(|c| {
                if c.is_control()
                    || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                {
                    ' '
                } else {
                    c
                }
            })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let ext = fallback_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "mp3".into());
    let title = clean(&track.title);
    let artist = clean(&track.artist);
    let base = match (title.is_empty(), artist.is_empty()) {
        (false, false) if !title.eq_ignore_ascii_case(&artist) => format!("{title} - {artist}"),
        (false, _) => title,
        (true, false) => artist,
        (true, true) => return fallback_name.to_string(),
    };
    let base: String = base.chars().take(90).collect();
    format!("{base}.{ext}")
}

/// Cached `(sha, sha_file)` for a track's URL, only when the file is on disk.
pub fn cached_for(track: &Track, audio_dir: &Path) -> Option<(String, String)> {
    let url = track.url.trim();
    let _guard = AUDIO_JSON_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let index = read_audio_index(audio_dir);
    for (sha, rec) in &index {
        if rec.source_url == url
            && !rec.sha_file.is_empty()
            && !rec.sha_file.contains('/')
            && !rec.sha_file.contains('\\')
            && audio_dir.join(&rec.sha_file).is_file()
        {
            return Some((sha.clone(), rec.sha_file.clone()));
        }
    }
    None
}

/// Record a finished download in `audio.json` (used after streaming a track in).
pub fn record_downloaded(
    track: &Track,
    audio_dir: &Path,
    sha: &str,
    sha_file: &str,
) -> Result<(), String> {
    let pid = std::process::id();
    let _guard = AUDIO_JSON_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut index = read_audio_index(audio_dir);
    index.insert(
        sha.to_string(),
        AudioRecord {
            title: track.title.clone(),
            artist: track.artist.clone(),
            source_url: track.url.trim().to_string(),
            license: track.license.clone(),
            sha_file: sha_file.to_string(),
            downloaded_at: Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        },
    );
    let json = serde_json::to_string_pretty(&index).map_err(|e| format!("encode failed: {e}"))?;
    let json_tmp = format!(".tmp-{pid}-audio");
    write_atomic(
        audio_dir,
        &json_tmp,
        &audio_json_path(audio_dir),
        json.as_bytes(),
    )
    .map_err(|e| format!("write failed: {e}"))?;
    Ok(())
}

pub fn ensure_downloaded(track: &Track, audio_dir: &Path) -> Result<(String, String), String> {
    let (url, name) = source_target(track)?;
    let url = url.as_str();

    {
        let _guard = AUDIO_JSON_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let index = read_audio_index(audio_dir);
        for (sha, rec) in &index {
            if rec.source_url == url
                && !rec.sha_file.is_empty()
                && !rec.sha_file.contains('/')
                && !rec.sha_file.contains('\\')
                && audio_dir.join(&rec.sha_file).is_file()
            {
                return Ok((sha.clone(), rec.sha_file.clone()));
            }
        }
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(AUDIO_TIMEOUT)
        .user_agent(HTTP_UA)
        .build()
        .map_err(|e| format!("client: {e}"))?;
    let resp = client
        .get(url)
        .send()
        .map_err(|e| format!("download failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("download failed: HTTP {status}"));
    }
    if resp.content_length().is_some_and(|n| n > AUDIO_MAX_BYTES) {
        return Err(format!(
            "track too large (limit {} MB)",
            AUDIO_MAX_BYTES / (1024 * 1024)
        ));
    }
    let mut bytes = Vec::new();
    let mut resp = resp;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = resp
            .read(&mut buf)
            .map_err(|e| format!("download failed: {e}"))?;
        if n == 0 {
            break;
        }
        if bytes.len() as u64 + n as u64 > AUDIO_MAX_BYTES {
            return Err(format!(
                "track too large (limit {} MB)",
                AUDIO_MAX_BYTES / (1024 * 1024)
            ));
        }
        bytes.extend_from_slice(&buf[..n]);
    }

    let sha = sha256_hex(&bytes);
    let sha12 = &sha[..12];
    let sha_file = format!("{sha12}_{name}");
    let pid = std::process::id();
    let body_tmp = format!(".tmp-{pid}-{sha12}");
    write_atomic(audio_dir, &body_tmp, &audio_dir.join(&sha_file), &bytes)
        .map_err(|e| format!("write failed: {e}"))?;

    record_downloaded(track, audio_dir, &sha, &sha_file)?;
    Ok((sha, sha_file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reels::ReelsConfig;
    use crate::store::Store;
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    /// Minimal raw HTTP stub on a loopback port; counts accepted connections.
    struct Stub {
        addr: SocketAddr,
        hits: Arc<AtomicUsize>,
        _handle: JoinHandle<()>,
    }

    impl Stub {
        fn new(handler: impl Fn(&str, &mut TcpStream) + Send + Sync + 'static) -> Stub {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let handler = Arc::new(handler);
            let hits2 = Arc::clone(&hits);
            let handle = thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut sock) = stream else { break };
                    hits2.fetch_add(1, Ordering::SeqCst);
                    let h = Arc::clone(&handler);
                    thread::spawn(move || {
                        let mut head = Vec::new();
                        let mut buf = [0u8; 4096];
                        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                            match sock.read(&mut buf) {
                                Ok(0) | Err(_) => return,
                                Ok(n) => head.extend_from_slice(&buf[..n]),
                            }
                        }
                        h(&String::from_utf8_lossy(&head), &mut sock);
                    });
                }
            });
            Stub {
                addr,
                hits,
                _handle: handle,
            }
        }

        fn url(&self, path: &str) -> String {
            format!("http://{}{}", self.addr, path)
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }
    }

    fn reply(sock: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        let _ = sock.write_all(head.as_bytes());
        let _ = sock.write_all(body);
    }

    fn track(id: &str, url: &str, tags: &[&str]) -> Track {
        Track {
            id: id.into(),
            title: format!("Title {id}"),
            artist: "Artist".into(),
            license: "CC0".into(),
            url: url.into(),
            duration: Some(42.0),
            tags: tags.iter().map(|s| s.to_string()).collect(),
            lang: String::new(),
            source: String::new(),
            quality: String::new(),
            album: String::new(),
            source_page: String::new(),
            popularity: 0,
        }
    }

    fn write_bundled(assets: &std::path::Path, tracks: serde_json::Value) {
        std::fs::create_dir_all(assets).unwrap();
        let body = serde_json::json!({
            "note": "test",
            "tracks": tracks,
        });
        std::fs::write(assets.join("reels-music.json"), body.to_string()).unwrap();
    }

    fn three_bundled() -> serde_json::Value {
        serde_json::json!([
            {"id":"b1","title":"B1","artist":"A","license":"CC0","url":"","duration":30,"tags":["calm"]},
            {"id":"b2","title":"B2","artist":"A","license":"CC0","url":"","duration":31,"tags":["upbeat"]},
            {"id":"b3","title":"B3","artist":"A","license":"CC0","url":"","duration":32,"tags":["calm"]},
            {"id":"b4","title":"B4","artist":"A","license":"CC0","url":"","duration":33,"tags":["happy"]}
        ])
    }

    // --- load_catalogue -----------------------------------------------------

    #[test]
    fn bundled_skips_empty_urls_and_keeps_others() {
        let td = tempfile::tempdir().unwrap();
        let assets = td.path().join("assets");
        write_bundled(
            &assets,
            serde_json::json!([
                {"id":"b1","title":"B1","artist":"A","license":"CC0","url":"","duration":30,"tags":["calm"]},
                {"id":"b2","title":"B2","artist":"A","license":"CC0","url":"http://127.0.0.1:1/b2.mp3","duration":31,"tags":["upbeat"]},
                {"id":"b3","title":"B3","artist":"A","license":"CC0","url":"  ","duration":32,"tags":["calm"]},
                {"id":"b4","title":"B4","artist":"A","license":"CC0","url":"http://127.0.0.1:1/b4.ogg","duration":33,"tags":["happy"]}
            ]),
        );
        let reels = td.path().join("reels");
        let cfg = ReelsConfig::default();
        let got = load_catalogue(&assets, &reels, &cfg);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].id, "b2");
        assert_eq!(got[1].id, "b4");
        assert!(got.iter().all(|t| t.source == "bundled"));
        assert_eq!(got[0].duration, Some(31.0));
    }

    #[test]
    fn bundled_three_entries_from_temp_dir() {
        let td = tempfile::tempdir().unwrap();
        let assets = td.path().join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(
            assets.join("reels-music.json"),
            r#"{"tracks":[
                {"id":"a","title":"A","artist":"X","license":"CC0","url":"http://127.0.0.1:1/a.mp3","duration":10,"tags":["calm"]},
                {"id":"b","title":"B","artist":"X","license":"CC0","url":"http://127.0.0.1:1/b.mp3","duration":20,"tags":["upbeat"]},
                {"id":"c","title":"C","artist":"X","license":"CC0","url":"","duration":30,"tags":["calm"]},
                {"id":"d","title":"D","artist":"X","license":"CC0","url":"http://127.0.0.1:1/d.mp3","duration":40,"tags":["happy"]}
            ]}"#,
        )
        .unwrap();
        let got = load_catalogue(&assets, &td.path().join("reels"), &ReelsConfig::default());
        assert_eq!(got.len(), 3);
        assert_eq!(
            got.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", "d"]
        );
    }

    #[test]
    fn shipped_bundled_asset_ships_open_tracks_for_three_languages() {
        let assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets");
        let td = tempfile::tempdir().unwrap();
        let got = load_catalogue(&assets, &td.path().join("reels"), &ReelsConfig::default());
        assert!(
            !got.is_empty(),
            "shipped catalogue should suggest tracks out of the box"
        );
        for lang in ["hindi", "bhojpuri", "english"] {
            assert!(
                got.iter().any(|t| t.lang == lang),
                "catalogue should include at least one {lang} track"
            );
        }
        for t in &got {
            assert!(
                t.url.starts_with("https://") || t.url.starts_with("http://"),
                "{} has a non-http url",
                t.id
            );
            assert!(!t.license.trim().is_empty(), "{} has no license", t.id);
            assert!(!t.artist.trim().is_empty(), "{} has no artist", t.id);
        }
        let raw = std::fs::read_to_string(assets.join("reels-music.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(v["note"].as_str().unwrap().contains("url"));
        // The shipped catalogue is high-quality only: every track declares a
        // bitrate of at least 256 kbps.
        assert!(
            got.len() >= 100,
            "expected a large scraped catalogue, got {}",
            got.len()
        );
        for t in &got {
            let kbps: u32 = t
                .quality
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("{} has no quality bitrate: {:?}", t.id, t.quality));
            assert!(kbps >= 256, "{} is below high quality: {}", t.id, t.quality);
        }
        // 2025-2027 releases are tagged `recent` and sort to the top of Popular.
        let recent: Vec<&Track> = got
            .iter()
            .filter(|t| t.tags.iter().any(|x| x == "recent"))
            .collect();
        assert!(
            recent.len() >= 30,
            "expected 2025-2027 recent releases, got {}",
            recent.len()
        );
        assert!(
            recent.iter().any(|t| t.title.contains("Saiyaara")
                || t.title.contains("Dhurandhar")
                || t.title == "Aakhri Ishq"),
            "recent shelf should include 2025-27 hits: {:?}",
            recent.iter().map(|t| &t.title).take(10).collect::<Vec<_>>()
        );
        let mut sorted = got.clone();
        sort_tracks(
            &mut sorted,
            Some("popular"),
            &std::collections::HashMap::new(),
        );
        assert!(
            sorted[0].tags.iter().any(|x| x == "recent"),
            "recent releases should top the popular list"
        );
    }

    #[test]
    fn sort_tracks_orders_by_popularity_and_title_with_plays_boost() {
        let mut a = track("a", "http://x/a.mp3", &[]);
        a.title = "B Song".into();
        a.popularity = 10;
        let mut b = track("b", "http://x/b.mp3", &[]);
        b.title = "A Song".into();
        b.popularity = 90;
        let mut tracks = vec![a.clone(), b.clone()];
        let empty = std::collections::HashMap::new();
        sort_tracks(&mut tracks, Some("popular"), &empty);
        assert_eq!(tracks[0].id, "b");
        // one play counts as +1000, beating the catalogue baseline
        let mut plays = std::collections::HashMap::new();
        plays.insert("a".to_string(), 1i64);
        sort_tracks(&mut tracks, Some("popular"), &plays);
        assert_eq!(tracks[0].id, "a");
        sort_tracks(&mut tracks, Some("title"), &empty);
        assert_eq!(tracks[0].id, "b");
        let mut fresh = vec![a, b];
        sort_tracks(&mut fresh, None, &empty);
        assert_eq!(fresh[0].id, "a", "default order leaves the list untouched");
    }

    #[test]
    fn curated_playlists_pick_popular_tracks_per_tag_and_language() {
        let mut h = track("h1", "http://x/h1.mp3", &["romantic"]);
        h.lang = "hindi".into();
        h.popularity = 500;
        let mut h2 = track("h2", "http://x/h2.mp3", &["party"]);
        h2.lang = "hindi".into();
        h2.popularity = 900;
        let mut e = track("e1", "http://x/e1.mp3", &[]);
        e.lang = "english".into();
        e.popularity = 10;
        let tracks = vec![h, h2, e];
        let empty = std::collections::HashMap::new();
        let lists = curated_playlists(&tracks, &empty);
        let ids = |name: &str| -> Vec<String> {
            lists
                .iter()
                .find(|(_, n, _)| *n == name)
                .map(|(_, _, v)| v.iter().map(|t| t.id.clone()).collect())
                .unwrap_or_default()
        };
        // round-robin across languages: hindi, english, then the next hindi
        assert_eq!(ids("Top Hits"), vec!["h2", "e1", "h1"]);
        assert_eq!(ids("Bollywood Hits"), vec!["h2", "h1"]);
        assert_eq!(ids("Romantic"), vec!["h1"]);
        assert_eq!(ids("Party Mix"), vec!["h2"]);
        assert!(ids("Bhojpuri Hits").is_empty());
        assert_eq!(ids("English Classics"), vec!["e1"]);
    }

    #[test]
    fn record_play_and_playlist_crud_round_trip() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("reels");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(record_play(&dir, "alice", "t1").unwrap(), 1);
        assert_eq!(record_play(&dir, "alice", "t1").unwrap(), 2);
        assert_eq!(record_play(&dir, "bob", "t1").unwrap(), 1);
        assert_eq!(play_counts(&dir, "alice").get("t1"), Some(&2));
        assert_eq!(play_counts(&dir, "bob").get("t1"), Some(&1));
        assert!(play_counts(&dir, "nobody").is_empty());

        // playlists: create, dedupe, limit, replace and delete
        let pl = save_playlist(
            &dir,
            "alice",
            "",
            "Road Trip",
            &["t1".into(), "t2".into(), "t1".into()],
        )
        .unwrap();
        assert_eq!(pl.track_ids, vec!["t1", "t2"]);
        assert_eq!(list_playlists(&dir, "alice").len(), 1);
        assert!(list_playlists(&dir, "bob").is_empty());
        assert!(save_playlist(&dir, "alice", "", "  ", &[]).is_err());

        let updated = save_playlist(&dir, "alice", &pl.id, "Road Trip 2", &["t3".into()]).unwrap();
        assert_eq!(updated.name, "Road Trip 2");
        assert_eq!(updated.track_ids, vec!["t3"]);
        assert!(save_playlist(&dir, "alice", "pl-missing", "x", &[]).is_err());
        assert!(delete_playlist(&dir, "alice", &pl.id));
        assert!(!delete_playlist(&dir, "alice", &pl.id));
        assert!(list_playlists(&dir, "alice").is_empty());
    }

    #[test]
    fn filter_tracks_matches_title_artist_album_tags_and_lang() {
        let mut a = track("a", "http://x/a.mp3", &["romantic"]);
        a.title = "Tum Hi Ho".into();
        a.artist = "Arijit Singh".into();
        a.album = "Aashiqui 2".into();
        a.lang = "hindi".into();
        let mut b = track("b", "http://x/b.mp3", &["party"]);
        b.title = "Shape of You".into();
        b.artist = "Ed Sheeran".into();
        b.lang = "english".into();
        let tracks = vec![a, b];
        assert_eq!(filter_tracks(&tracks, None, None).len(), 2);
        assert_eq!(
            filter_tracks(&tracks, Some("tum hi"), None)
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );
        assert_eq!(filter_tracks(&tracks, Some("ARIJIT"), None)[0].id, "a");
        assert_eq!(filter_tracks(&tracks, Some("aashiqui"), None)[0].id, "a");
        assert_eq!(filter_tracks(&tracks, Some("party"), None)[0].id, "b");
        assert_eq!(filter_tracks(&tracks, None, Some("hindi"))[0].id, "a");
        assert_eq!(filter_tracks(&tracks, None, Some("all")).len(), 2);
        assert!(filter_tracks(&tracks, None, Some("klingon")).is_empty());
        assert!(filter_tracks(&tracks, Some("zzz"), None).is_empty());
    }

    #[test]
    fn remote_catalogue_merged_deduped_and_cached() {
        let td = tempfile::tempdir().unwrap();
        let assets = td.path().join("assets");
        write_bundled(&assets, three_bundled());
        let stub = Stub::new(|_head, sock| {
            let body = r#"{"tracks":[
                {"id":"r1","title":"R1","artist":"Y","license":"CC0","url":"http://127.0.0.1:1/r1.mp3","duration":45,"tags":["calm"]},
                {"id":"r2","title":"R2","artist":"Y","license":"CC0","url":"http://127.0.0.1:1/r2.mp3","duration":46,"tags":["upbeat"]},
                {"id":"r3","title":"R3","artist":"Y","license":"CC0","url":"","duration":47,"tags":["calm"]}
            ]}"#;
            reply(sock, "200 OK", "application/json", body.as_bytes());
        });
        let reels = td.path().join("reels");
        let cfg = ReelsConfig {
            music_sources: vec![stub.url("/cat.json")],
            ..Default::default()
        };
        let got = load_catalogue(&assets, &reels, &cfg);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].id, "r1");
        assert_eq!(got[1].id, "r2");
        assert!(got.iter().all(|t| t.source == "catalogue"));
        assert_eq!(stub.hits(), 1);
        let cache: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(reels.join("catalogue-cache.json")).unwrap(),
        )
        .unwrap();
        assert!(cache["fetched_at_unix"].as_u64().unwrap() > 0);
        assert_eq!(cache["tracks"].as_array().unwrap().len(), 2);
        assert_eq!(cache["tracks"][0]["id"], "r1");
        // second call is served from the fresh cache without HTTP
        let again = load_catalogue(&assets, &reels, &cfg);
        assert_eq!(again.len(), 2);
        assert_eq!(stub.hits(), 1);
    }

    #[test]
    fn remote_duplicate_ids_skipped_bundled_first() {
        let td = tempfile::tempdir().unwrap();
        let assets = td.path().join("assets");
        write_bundled(
            &assets,
            serde_json::json!([
                {"id":"b1","title":"B1","artist":"A","license":"CC0","url":"http://127.0.0.1:1/b1.mp3","duration":30,"tags":["calm"]},
                {"id":"b2","title":"B2","artist":"A","license":"CC0","url":"","duration":31,"tags":["upbeat"]}
            ]),
        );
        let stub = Stub::new(|_head, sock| {
            let body = r#"{"tracks":[
                {"id":"b1","title":"Remote B1","artist":"Y","license":"CC0","url":"http://127.0.0.1:1/x.mp3","duration":45,"tags":[]},
                {"id":"r2","title":"R2","artist":"Y","license":"CC0","url":"http://127.0.0.1:1/r2.mp3","duration":46,"tags":[]},
                {"id":"r2","title":"R2 again","artist":"Y","license":"CC0","url":"http://127.0.0.1:1/r2b.mp3","duration":46,"tags":[]}
            ]}"#;
            reply(sock, "200 OK", "application/json", body.as_bytes());
        });
        let cfg = ReelsConfig {
            music_sources: vec![stub.url("/cat.json")],
            ..Default::default()
        };
        let got = load_catalogue(&assets, &td.path().join("reels"), &cfg);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].id, "b1");
        assert_eq!(got[0].title, "B1");
        assert_eq!(got[0].source, "bundled");
        assert_eq!(got[1].id, "r2");
        assert_eq!(got[1].source, "catalogue");
    }

    #[test]
    fn fresh_cache_used_without_http_and_allow_online_false_skips_everything() {
        let td = tempfile::tempdir().unwrap();
        let assets = td.path().join("assets");
        write_bundled(&assets, three_bundled());
        let reels = td.path().join("reels");
        std::fs::create_dir_all(&reels).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let cache = serde_json::json!({
            "fetched_at_unix": now - 60,
            "tracks": [
                {"id":"c1","title":"C1","artist":"Z","license":"CC0","url":"http://127.0.0.1:1/c1.mp3","duration":10,"tags":["calm"],"source":"catalogue"}
            ]
        });
        std::fs::write(reels.join("catalogue-cache.json"), cache.to_string()).unwrap();
        let stub = Stub::new(|_head, sock| {
            reply(sock, "200 OK", "application/json", b"{\"tracks\":[]}");
        });
        let cfg = ReelsConfig {
            music_sources: vec![stub.url("/cat.json")],
            ..Default::default()
        };
        let got = load_catalogue(&assets, &reels, &cfg);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "c1");
        assert_eq!(got[0].source, "catalogue");
        assert_eq!(stub.hits(), 0);

        // allow_online_music=false: only the bundled file, no cache, no HTTP
        let mut off = cfg.clone();
        off.allow_online_music = false;
        let got = load_catalogue(&assets, &reels, &off);
        assert!(got.is_empty());
        assert_eq!(stub.hits(), 0);
    }

    #[test]
    fn stale_cache_is_refetched() {
        let td = tempfile::tempdir().unwrap();
        let assets = td.path().join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        let reels = td.path().join("reels");
        std::fs::create_dir_all(&reels).unwrap();
        let cache = serde_json::json!({
            "fetched_at_unix": 1000,
            "tracks": [{"id":"old","title":"Old","artist":"Z","license":"CC0","url":"http://127.0.0.1:1/old.mp3","source":"catalogue"}]
        });
        std::fs::write(reels.join("catalogue-cache.json"), cache.to_string()).unwrap();
        let stub = Stub::new(|_head, sock| {
            let body = r#"{"tracks":[{"id":"new","title":"New","artist":"Z","license":"CC0","url":"http://127.0.0.1:1/new.mp3"}]}"#;
            reply(sock, "200 OK", "application/json", body.as_bytes());
        });
        let cfg = ReelsConfig {
            music_sources: vec![stub.url("/cat.json")],
            ..Default::default()
        };
        let got = load_catalogue(&assets, &reels, &cfg);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "new");
        assert_eq!(stub.hits(), 1);
    }

    #[test]
    fn unreachable_music_source_returns_bundled_quickly() {
        let td = tempfile::tempdir().unwrap();
        let assets = td.path().join("assets");
        write_bundled(
            &assets,
            serde_json::json!([
                {"id":"b1","title":"B1","artist":"A","license":"CC0","url":"http://127.0.0.1:1/b1.mp3","duration":30,"tags":["calm"]}
            ]),
        );
        let cfg = ReelsConfig {
            music_sources: vec!["http://127.0.0.1:1/x.json".into()],
            ..Default::default()
        };
        let start = Instant::now();
        let got = load_catalogue(&assets, &td.path().join("reels"), &cfg);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "b1");
        assert!(start.elapsed().as_secs_f64() < 5.0);
    }

    #[test]
    fn remote_http_error_and_html_and_file_url_skipped() {
        let td = tempfile::tempdir().unwrap();
        let assets = td.path().join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        let stub = Stub::new(|head, sock| {
            if head.starts_with("GET /err.json") {
                reply(sock, "500 Internal Server Error", "text/plain", b"boom");
            } else {
                reply(sock, "200 OK", "text/html", b"<html>not json</html>");
            }
        });
        let cfg = ReelsConfig {
            music_sources: vec![
                stub.url("/err.json"),
                stub.url("/html.json"),
                "file:///etc/x.json".into(),
                "not a url".into(),
            ],
            ..Default::default()
        };
        let got = load_catalogue(&assets, &td.path().join("reels"), &cfg);
        assert!(got.is_empty());
        assert_eq!(stub.hits(), 2);
        // an all-failed fetch is not cached, so a later call retries the sources
        let _ = load_catalogue(&assets, &td.path().join("reels"), &cfg);
        assert_eq!(stub.hits(), 4);
        assert!(!td
            .path()
            .join("reels")
            .join("catalogue-cache.json")
            .exists());
    }

    // --- suggest ------------------------------------------------------------

    #[test]
    fn suggest_filters_by_mood_and_rotates_deterministically() {
        let tracks = vec![
            track("t1", "http://x/1.mp3", &["calm", "evening"]),
            track("t2", "http://x/2.mp3", &["upbeat"]),
            track("t3", "http://x/3.mp3", &["calm"]),
            track("t4", "http://x/4.mp3", &["happy"]),
        ];
        let rot = |seed: &str, n: usize| -> usize {
            let d = Sha256::digest(seed.as_bytes());
            (u64::from_be_bytes(d[..8].try_into().unwrap()) % n as u64) as usize
        };

        let all = suggest(&tracks, None, "2026-12-31");
        let mut exp: Vec<Track> = tracks.clone();
        exp.rotate_left(rot("2026-12-31", 4));
        assert_eq!(
            all.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            exp.iter().map(|t| t.id.as_str()).collect::<Vec<_>>()
        );
        // same inputs → same order
        assert_eq!(
            suggest(&tracks, None, "2026-12-31")
                .iter()
                .map(|t| t.id.clone())
                .collect::<Vec<_>>(),
            all.iter().map(|t| t.id.clone()).collect::<Vec<_>>()
        );

        // mood filter (case-insensitive) then rotate within the filtered set
        let calm = suggest(&tracks, Some("Calm"), "2026-12-31");
        assert_eq!(calm.len(), 2);
        assert!(calm.iter().all(|t| t.tags.iter().any(|tag| tag == "calm")));
        let mut exp_calm = vec!["t1", "t3"];
        exp_calm.rotate_left(rot("2026-12-31", 2));
        assert_eq!(
            calm.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            exp_calm
        );

        // unknown or empty mood falls back to all tracks
        assert_eq!(suggest(&tracks, Some("nope"), "2026-12-31").len(), 4);
        assert_eq!(suggest(&tracks, Some(""), "2026-12-31").len(), 4);
        assert_eq!(suggest(&tracks, Some("  "), "2026-12-31").len(), 4);

        // empty catalogue
        assert!(suggest(&[], Some("calm"), "2026-12-31").is_empty());
        assert!(suggest(&[], None, "2026-12-31").is_empty());
    }

    #[test]
    fn friendly_name_is_title_and_artist_with_extension() {
        let mut t = track("x", "https://example.test/a.mp3", &[]);
        t.title = "Achyutam Keshavam".into();
        t.artist = "Sublime Bhajans".into();
        assert_eq!(
            friendly_name(&t, "3c2e7a40a1be_Achyutam.mp3"),
            "Achyutam Keshavam - Sublime Bhajans.mp3"
        );
        // Same name in title/artist is not repeated; path separators are scrubbed.
        t.title = "Folk / Song".into();
        t.artist = "folk / song".into();
        assert_eq!(friendly_name(&t, "x.ogg"), "Folk Song.ogg");
        // Missing metadata falls back to the cached name.
        t.title = "".into();
        t.artist = "".into();
        assert_eq!(friendly_name(&t, "abc_song.mp3"), "abc_song.mp3");
    }

    #[test]
    fn suggest_with_filters_by_language_and_combines_with_mood() {
        let mut a = track("h1", "http://x/h1.mp3", &["calm", "devotional"]);
        a.lang = "hindi".into();
        let mut b = track("b1", "http://x/b1.mp3", &["upbeat", "folk"]);
        b.lang = "bhojpuri".into();
        let mut c = track("e1", "http://x/e1.mp3", &["calm", "jazz"]);
        c.lang = "english".into();
        let tracks = vec![a, b, c];
        let ids = |v: Vec<Track>| v.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
        assert_eq!(
            ids(suggest_with(&tracks, None, Some("hindi"), "2026-12-31")),
            vec!["h1"]
        );
        assert_eq!(
            ids(suggest_with(&tracks, None, Some("Bhojpuri"), "2026-12-31")),
            vec!["b1"]
        );
        assert_eq!(
            suggest_with(&tracks, None, Some("hindi"), "2026-12-31").len(),
            1
        );
        // language + mood: both applied; a mood with no match falls back to the
        // language-filtered list (same fallback as an unknown mood alone).
        assert_eq!(
            ids(suggest_with(
                &tracks,
                Some("calm"),
                Some("hindi"),
                "2026-12-31"
            )),
            vec!["h1"]
        );
        assert_eq!(
            ids(suggest_with(
                &tracks,
                Some("upbeat"),
                Some("hindi"),
                "2026-12-31"
            )),
            vec!["h1"]
        );
        // unknown language falls back to the full list
        assert_eq!(
            suggest_with(&tracks, None, Some("klingon"), "2026-12-31").len(),
            3
        );
        assert_eq!(suggest_with(&tracks, None, Some(""), "2026-12-31").len(), 3);
        assert_eq!(suggest_with(&tracks, None, None, "2026-12-31").len(), 3);
    }

    // --- available_audio ----------------------------------------------------

    fn record_file(store: &Store, slug: &str, name: &str, mime: &str, bytes: &[u8]) -> String {
        let tmp = store.temp_path();
        std::fs::write(&tmp, bytes).unwrap();
        let sha = crate::store::sha256_hex(bytes);
        store
            .record(
                slug,
                &tmp,
                sha.clone(),
                name,
                "camera",
                "upload",
                bytes.len() as i64,
                mime,
            )
            .unwrap();
        sha
    }

    #[test]
    fn available_audio_lists_library_audio_sorted_and_skips_duplicates() {
        let td = tempfile::tempdir().unwrap();
        let store = Store::open(td.path().to_path_buf()).unwrap();
        let login = store.register("Phone", "secret1").unwrap();
        let slug = login.slug;
        let sha_song = record_file(&store, &slug, "o_song.mp3", "audio/mpeg", b"mp3 bytes here");
        record_file(
            &store,
            &slug,
            "b_voice.wav",
            "application/octet-stream",
            b"wav bytes here!",
        );
        record_file(&store, &slug, "photo.jpg", "image/jpeg", b"jpeg bytes.....");
        record_file(&store, &slug, "notes.txt", "text/plain", b"text...........");
        // duplicate sighting of the same bytes under a different name is skipped
        let tmp = store.temp_path();
        std::fs::write(&tmp, b"mp3 bytes here").unwrap();
        let dup = store
            .record(
                &slug,
                &tmp,
                sha_song.clone(),
                "dup.mp3",
                "camera",
                "upload",
                14,
                "audio/mpeg",
            )
            .unwrap();
        assert!(dup.duplicate);

        let got = available_audio(&store);
        assert_eq!(
            got.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            vec!["b_voice.wav", "o_song.mp3"]
        );
        assert_eq!(got[1].sha, sha_song);
        assert_eq!(got[1].device, slug);
        assert_eq!(got[1].stored_as, dup.stored_as);
        assert!(got
            .iter()
            .all(|a| a.name != "dup.mp3" && a.name != "photo.jpg" && a.name != "notes.txt"));
    }

    // --- ensure_downloaded --------------------------------------------------

    #[test]
    fn download_writes_file_and_audio_json_then_serves_cache() {
        let td = tempfile::tempdir().unwrap();
        let audio_dir = td.path().join("reels").join("audio");
        let body: Vec<u8> = (0..1024u32).map(|i| (i % 251) as u8).collect();
        let expected: Vec<u8> = body.clone();
        let stub = Stub::new(move |_head, sock| {
            reply(sock, "200 OK", "audio/mpeg", &expected);
        });
        let url = stub.url("/music/x.mp3");
        let mut t = track("t1", &url, &["calm"]);
        t.artist = "Artist X".into();
        t.license = "CC0".into();

        let (sha, sha_file) = ensure_downloaded(&t, &audio_dir).unwrap();
        let exp_sha = crate::store::sha256_hex(&body);
        assert_eq!(sha, exp_sha);
        assert_eq!(sha_file, format!("{}_x.mp3", &exp_sha[..12]));
        assert_eq!(std::fs::read(audio_dir.join(&sha_file)).unwrap(), body);
        assert_eq!(stub.hits(), 1);
        // no leftover tmp files
        let tmp_left: Vec<_> = std::fs::read_dir(&audio_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
            .collect();
        assert!(tmp_left.is_empty());

        let index: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(audio_dir.join("audio.json")).unwrap())
                .unwrap();
        let entry = &index[&exp_sha];
        assert_eq!(entry["title"], "Title t1");
        assert_eq!(entry["artist"], "Artist X");
        assert_eq!(entry["source_url"], url.as_str());
        assert_eq!(entry["license"], "CC0");
        assert_eq!(entry["sha_file"], sha_file.as_str());
        assert!(entry["downloaded_at"].as_str().unwrap().len() >= 19);

        // second call: same URL cached → no HTTP request
        let (sha2, file2) = ensure_downloaded(&t, &audio_dir).unwrap();
        assert_eq!(sha2, sha);
        assert_eq!(file2, sha_file);
        assert_eq!(stub.hits(), 1);
    }

    #[test]
    fn download_accepts_query_string_and_sanitizes_name() {
        let td = tempfile::tempdir().unwrap();
        let audio_dir = td.path().join("reels").join("audio");
        let stub = Stub::new(|_head, sock| reply(sock, "200 OK", "audio/mpeg", b"abc"));
        let t = track("t1", &stub.url("/files/My_Song-2.MP3?token=abc&sig=1"), &[]);
        let (sha, sha_file) = ensure_downloaded(&t, &audio_dir).unwrap();
        assert_eq!(sha, crate::store::sha256_hex(b"abc"));
        // only ascii alnum, '-', '_', '.' survive; lowercased extension kept
        assert!(sha_file.ends_with("_My_Song-2.mp3"), "{sha_file}");
        assert!(audio_dir.join(&sha_file).exists());
    }

    #[test]
    fn download_rejects_content_length_over_limit() {
        let td = tempfile::tempdir().unwrap();
        let audio_dir = td.path().join("audio");
        let stub = Stub::new(|_head, sock| {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: audio/mpeg\r\ncontent-length: 15728641\r\nconnection: close\r\n\r\n";
            let _ = sock.write_all(head.as_bytes());
        });
        let t = track("t1", &stub.url("/big.mp3"), &[]);
        let err = ensure_downloaded(&t, &audio_dir).unwrap_err();
        assert!(err.to_ascii_lowercase().contains("too large"), "{err}");
        assert!(!audio_dir.join("audio.json").exists());
    }

    #[test]
    fn download_rejects_streamed_body_over_limit() {
        let td = tempfile::tempdir().unwrap();
        let audio_dir = td.path().join("audio");
        let stub = Stub::new(|_head, sock| {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: audio/mpeg\r\nconnection: close\r\n\r\n";
            if sock.write_all(head.as_bytes()).is_err() {
                return;
            }
            let chunk = vec![0u8; 64 * 1024];
            let mut sent = 0usize;
            let total = 15 * 1024 * 1024 + 4096;
            while sent < total {
                let n = chunk.len().min(total - sent);
                if sock.write_all(&chunk[..n]).is_err() {
                    break;
                }
                sent += n;
            }
        });
        let t = track("t1", &stub.url("/big.mp3"), &[]);
        let start = Instant::now();
        let err = ensure_downloaded(&t, &audio_dir).unwrap_err();
        assert!(err.to_ascii_lowercase().contains("too large"), "{err}");
        assert!(start.elapsed().as_secs_f64() < 20.0);
        assert!(!audio_dir.join("audio.json").exists());
    }

    #[test]
    fn download_rejects_http_error_and_non_http_and_bad_extension() {
        let td = tempfile::tempdir().unwrap();
        let audio_dir = td.path().join("audio");
        let stub =
            Stub::new(|_head, sock| reply(sock, "500 Internal Server Error", "text/plain", b"no"));
        let err =
            ensure_downloaded(&track("t1", &stub.url("/x.mp3"), &[]), &audio_dir).unwrap_err();
        assert!(err.contains("500"), "{err}");

        let err = ensure_downloaded(&track("t1", "file:///x.mp3", &[]), &audio_dir).unwrap_err();
        assert!(err.to_ascii_lowercase().contains("http"), "{err}");

        let err =
            ensure_downloaded(&track("t1", "ftp://127.0.0.1/x.mp3", &[]), &audio_dir).unwrap_err();
        assert!(err.to_ascii_lowercase().contains("http"), "{err}");

        let err =
            ensure_downloaded(&track("t1", &stub.url("/x.exe"), &[]), &audio_dir).unwrap_err();
        assert!(err.to_ascii_lowercase().contains("extension"), "{err}");

        let err =
            ensure_downloaded(&track("t1", &stub.url("/noext"), &[]), &audio_dir).unwrap_err();
        assert!(err.to_ascii_lowercase().contains("extension"), "{err}");

        // the URL path itself must end with the extension (no trailing slash)
        let err =
            ensure_downloaded(&track("t1", &stub.url("/x.mp3/"), &[]), &audio_dir).unwrap_err();
        assert!(err.to_ascii_lowercase().contains("extension"), "{err}");

        let err = ensure_downloaded(&track("t1", "", &[]), &audio_dir).unwrap_err();
        assert!(err.to_ascii_lowercase().contains("http"), "{err}");

        // only the one 500 request was made (the rejected URLs never hit the server)
        assert_eq!(stub.hits(), 1);
    }
}
