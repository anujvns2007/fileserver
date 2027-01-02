//! Per-device storage: device registry (name + PIN), sanitized folder slugs,
//! content-addressed files, and an append-only JSONL index per device.

use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

const MAX_SLUG: usize = 40;
const MAX_NAME: usize = 200;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DeviceRecord {
    /// Hashed password (sha256 hex) for registered accounts. Legacy device records
    /// carry a 4-digit PIN and `legacy = true`.
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub legacy: bool,
    /// Pre-register records stored a 4-digit PIN in plain text; migrated on load.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pin: String,
    pub slug: String,
    pub first_seen: String,
    /// Hashed bearer tokens (sha256 hex) of live sessions; empty = legacy record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BinRecord {
    pub id: String,
    pub device: String,
    pub stored_as: String,
    pub name: String,
    pub hash: String,
    pub category: String,
    pub source: String,
    pub size: i64,
    pub mime: String,
    pub received: String,
    pub deleted_at: String,
    pub expires_at: String,
    pub bin_file: String,
}

/// Retention window for deleted files before permanent removal.
pub const BIN_RETENTION_DAYS: u64 = 30;
const BIN_RETENTION_SECS: u64 = BIN_RETENTION_DAYS * 86400;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileEntry {
    pub hash: String,
    pub name: String,
    pub category: String,
    pub source: String,
    pub size: i64,
    pub mime: String,
    pub received: String,
    pub stored_as: String,
    /// Set on duplicate sightings: stored_as of the first copy (may live in another account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
    /// Account slug that holds `duplicate_of` (only set on cross-account sightings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_owner: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RecordResult {
    pub duplicate: bool,
    pub stored_as: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginError {
    WrongPassword,
    AlreadyExists,
    Invalid,
}

#[derive(Debug, Clone)]
pub struct DeviceLogin {
    pub slug: String,
    pub created: bool,
    /// Bearer token handed to the client once (only the hash is stored).
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkOutcome {
    /// Chunk written; `received` is the new total length.
    Appended { received: u64 },
    /// Session was already written past this offset (idempotent retry); no write.
    AlreadyHas { received: u64 },
    /// Client is ahead of the temp file; it must rewind to `received`.
    OffsetAhead { received: u64 },
    /// `final` was set and the file was recorded.
    Finished {
        duplicate: bool,
        stored_as: String,
        hash: String,
        received: u64,
    },
    /// No such session (expired/cancelled) — client should restart from 0.
    NoSession,
}

#[derive(Debug)]
struct UploadSession {
    tmp: PathBuf,
    sha: Sha256,
    received: u64,
    seen: bool,
}

#[derive(Debug, Clone)]
struct FinishedInfo {
    duplicate: bool,
    stored_as: String,
    hash: String,
    received: u64,
    at: std::time::Instant,
}

/// In-memory metadata for one account, loaded once from `received.jsonl` and kept
/// in sync by record/delete/restore. Avoids re-reading and re-parsing the JSONL on
/// every list / duplicate check / byte count (the 100k-file bottleneck).
#[derive(Default)]
struct AcctIndex {
    /// Live files (duplicate_of none, bytes present on disk), in index file order.
    entries: Vec<FileEntry>,
    /// hash -> position in `entries` (first live copy).
    by_hash: HashMap<String, usize>,
    /// Duplicate sightings (no bytes stored).
    sightings: Vec<FileEntry>,
    /// Every hash ever recorded for this account (live + sightings), for dedupe.
    hashes: HashSet<String>,
    /// Sum of live entry sizes.
    bytes: u64,
}

impl AcctIndex {
    fn insert_live(&mut self, e: FileEntry) {
        if let Some(i) = self.by_hash.get(&e.hash) {
            let _ = i;
            self.entries.push(e);
            return;
        }
        let idx = self.entries.len();
        self.hashes.insert(e.hash.clone());
        self.bytes += e.size.max(0) as u64;
        self.by_hash.insert(e.hash.clone(), idx);
        self.entries.push(e);
    }
    fn insert_sighting(&mut self, e: FileEntry) {
        self.hashes.insert(e.hash.clone());
        self.sightings.push(e);
    }
    fn rebuild_hashes(&mut self) {
        self.hashes.clear();
        for e in &self.entries {
            self.hashes.insert(e.hash.clone());
        }
        for e in &self.sightings {
            self.hashes.insert(e.hash.clone());
        }
    }
    fn remove_by_stored(&mut self, stored_as: &str, hash: &str) {
        if let Some(pos) = self.entries.iter().position(|e| e.stored_as == stored_as) {
            let e = self.entries.remove(pos);
            self.bytes = self.bytes.saturating_sub(e.size.max(0) as u64);
        }
        self.by_hash.clear();
        for (i, e) in self.entries.iter().enumerate() {
            self.by_hash.entry(e.hash.clone()).or_insert(i);
        }
        let _ = hash;
        self.rebuild_hashes();
    }
}

pub struct Store {
    dest: PathBuf,
    devices: Mutex<HashMap<String, DeviceRecord>>,
    index: Mutex<HashMap<String, AcctIndex>>,
    sessions: Mutex<HashMap<(String, String), UploadSession>>,
    completed: Mutex<HashMap<(String, String), FinishedInfo>>,
    bin: Mutex<Vec<BinRecord>>,
    /// Per-hash media metadata (EXIF taken_at, video duration) from `<dest>/media.jsonl`.
    media: Mutex<HashMap<String, crate::media::MediaMeta>>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct MediaRec {
    hash: String,
    #[serde(flatten)]
    meta: crate::media::MediaMeta,
}

fn now_human() -> String {
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Simple UTC-ish formatting without extra deps: use chrono-free math.
    format_unix(secs)
}

fn parse_unix(s: &str) -> u64 {
    // Parse "YYYY-MM-DD HH:MM:SS" (UTC) back to unix seconds.
    let b = s.as_bytes();
    if b.len() < 19 {
        return 0;
    }
    let num = |a: usize, z: usize| -> i64 { s[a..z].parse().unwrap_or(0) };
    let (y, mo, d, h, mi, se) = (
        num(0, 4),
        num(5, 7),
        num(8, 10),
        num(11, 13),
        num(14, 16),
        num(17, 19),
    );
    // civil -> days since epoch (Howard Hinnant's algorithm)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    (days * 86400 + h * 3600 + mi * 60 + se).max(0) as u64
}

fn format_unix(secs: u64) -> String {
    // Convert unix seconds to YYYY-MM-DD HH:MM:SS UTC (civil calendar algorithm).
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if mo <= 2 { 1 } else { 0 };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, mo, d, h, m, s)
}

/// `"Ashish's S24 🔥"` -> `"ashish-s-s24"`.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let out = out.trim_matches('-').to_string();
    let out: String = out.chars().take(MAX_SLUG).collect();
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        let mut h = Sha256::new();
        h.update(name.as_bytes());
        let hex = hex(&h.finalize());
        format!("device-{}", &hex[..8])
    } else {
        out
    }
}

/// Keep Unicode, strip path separators and dangerous chars, cap length.
pub fn safe_filename(name: &str) -> Option<String> {
    let base = name.replace('\\', "/");
    let base = base.split('/').rfind(|s| !s.is_empty())?;
    let mut out: String = base
        .chars()
        .map(|c| match c {
            '\u{0}'..='\u{1f}'
            | '\u{7f}'
            | '/'
            | '\\'
            | ':'
            | '*'
            | '?'
            | '"'
            | '<'
            | '>'
            | '|' => '_',
            _ => c,
        })
        .collect();
    out = out.trim_matches(|c: char| c == ' ' || c == '.').to_string();
    if out.is_empty() || out == "." || out == ".." {
        return None;
    }
    if out.chars().count() > MAX_NAME {
        let ext = out
            .rsplit_once('.')
            .map(|(_, e)| e.to_string())
            .filter(|e| e.len() <= 16);
        match ext {
            Some(e) => {
                let stem: String = out.chars().take(MAX_NAME - e.len() - 1).collect();
                out = format!("{}.{}", stem, e);
            }
            None => out = out.chars().take(MAX_NAME).collect(),
        }
    }
    Some(out)
}

pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(s, "{:02x}", b);
    }
    s
}

/// Live bearer sessions kept per account (oldest dropped on login).
const MAX_SESSIONS: usize = 16;

/// Write a file and fsync it (crash-safe rename source). Private (0600) on Unix.
fn write_synced(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Make a private directory (0700) on Unix; ignored elsewhere.
fn restrict_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Fsync a directory after a rename/create so the new entry survives power loss.
fn sync_dir(dir: Option<&Path>) {
    if let Some(d) = dir {
        if let Ok(f) = std::fs::File::open(d) {
            let _ = f.sync_all();
        }
    }
}

/// Random bearer token (~240 bits from two UUIDv4s).
pub fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex(&h.finalize())
}

/// Hash a password with Argon2id (random per-user salt, PHC string).
pub fn hash_password(password: &str) -> String {
    use argon2::password_hash::PasswordHasher;
    use argon2::Argon2;
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .unwrap_or_else(|_| sha256_hex(password.as_bytes()))
}

/// Constant-time-ish legacy check for pre-Argon2 SHA-256 hex hashes.
fn is_legacy_hash(stored: &str) -> bool {
    stored.len() == 64 && stored.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Verify a password against either an Argon2 PHC string or a legacy SHA-256 hex hash.
/// Returns (ok, needs_upgrade).
pub fn verify_password(password: &str, stored: &str) -> (bool, bool) {
    if stored.starts_with("$argon2") {
        use argon2::password_hash::{PasswordHash, PasswordVerifier};
        use argon2::Argon2;
        let ok = PasswordHash::new(stored)
            .map(|parsed| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &parsed)
                    .is_ok()
            })
            .unwrap_or(false);
        (ok, false)
    } else if is_legacy_hash(stored) {
        let legacy = sha256_hex(password.as_bytes());
        // compare in constant time over equal-length hex
        let a = legacy.as_bytes();
        let b = stored.to_ascii_lowercase();
        let b = b.as_bytes();
        let mut diff = 0u8;
        for i in 0..a.len().min(b.len()) {
            diff |= a[i] ^ b[i];
        }
        let ok = diff == 0 && a.len() == b.len();
        (ok, ok)
    } else {
        (false, false)
    }
}

fn sanitize_label(label: &str, default: &str) -> String {
    let cleaned: String = label
        .chars()
        .map(|c| match c {
            '\u{0}'..='\u{1f}'
            | '\u{7f}'
            | '/'
            | '\\'
            | ':'
            | '*'
            | '?'
            | '"'
            | '<'
            | '>'
            | '|' => '_',
            _ => c,
        })
        .collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        default.to_string()
    } else {
        cleaned.chars().take(80).collect()
    }
}

impl Store {
    pub fn open(dest: PathBuf) -> io::Result<Store> {
        std::fs::create_dir_all(dest.join("devices"))?;
        std::fs::create_dir_all(dest.join(".tmp"))?;
        std::fs::create_dir_all(dest.join("certs"))?;
        restrict_dir(&dest);
        restrict_dir(&dest.join("devices"));
        restrict_dir(&dest.join(".tmp"));
        restrict_dir(&dest.join("certs"));
        let devices_path = dest.join("devices.json");
        let mut devices: HashMap<String, DeviceRecord> = if devices_path.exists() {
            serde_json::from_str(&std::fs::read_to_string(&devices_path)?).unwrap_or_default()
        } else {
            HashMap::new()
        };
        // Migrate legacy PIN records: the PIN becomes the password.
        let mut migrated = false;
        for rec in devices.values_mut() {
            if rec.password.is_empty() && !rec.pin.is_empty() {
                rec.password = hash_password(&rec.pin);
                rec.legacy = true;
                rec.pin.clear();
                migrated = true;
            }
        }
        // Load per-device metadata indexes once into memory (kept in sync afterwards).
        let mut index: HashMap<String, AcctIndex> = HashMap::new();
        for rec in devices.values() {
            let p = dest.join("devices").join(&rec.slug).join("received.jsonl");
            let files_dir = dest.join("devices").join(&rec.slug).join("files");
            let mut acct = AcctIndex::default();
            if let Ok(text) = std::fs::read_to_string(&p) {
                for line in text.lines() {
                    if let Ok(e) = serde_json::from_str::<FileEntry>(line) {
                        if e.duplicate_of.is_none() && files_dir.join(&e.stored_as).exists() {
                            acct.insert_live(e);
                        } else if e.duplicate_of.is_some() {
                            acct.insert_sighting(e);
                        }
                    }
                }
            }
            index.insert(rec.slug.clone(), acct);
        }
        let bin_path = dest.join(".bin").join("index.json");
        let bin: Vec<BinRecord> = std::fs::read_to_string(&bin_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let mut media: HashMap<String, crate::media::MediaMeta> = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(dest.join("media.jsonl")) {
            for line in text.lines() {
                if let Ok(rec) = serde_json::from_str::<MediaRec>(line) {
                    media.insert(rec.hash, rec.meta);
                }
            }
        }
        let store = Store {
            dest,
            devices: Mutex::new(devices),
            index: Mutex::new(index),
            sessions: Mutex::new(HashMap::new()),
            completed: Mutex::new(HashMap::new()),
            bin: Mutex::new(bin),
            media: Mutex::new(media),
        };
        let _ = store.purge_expired();
        if migrated {
            let devs = store.devices.lock().unwrap();
            store.save_devices_locked(&devs);
        }
        store.sweep_tmp();
        Ok(store)
    }

    pub fn dest(&self) -> &Path {
        &self.dest
    }

    pub fn devices_file(&self) -> PathBuf {
        self.dest.join("devices.json")
    }

    pub fn device_dir(&self, slug: &str) -> PathBuf {
        self.dest.join("devices").join(slug)
    }

    pub fn files_dir(&self, slug: &str) -> PathBuf {
        self.device_dir(slug).join("files")
    }

    /// Media metadata for a content hash (EXIF taken_at, video duration), if known.
    pub fn media_meta(&self, hash: &str) -> Option<crate::media::MediaMeta> {
        self.media.lock().unwrap().get(hash).cloned()
    }

    /// Store media metadata for a hash (append last-wins to `<dest>/media.jsonl` + fsync).
    pub fn set_media_meta(&self, hash: &str, meta: crate::media::MediaMeta) -> io::Result<()> {
        let rec = MediaRec {
            hash: hash.to_string(),
            meta: meta.clone(),
        };
        let path = self.dest.join("media.jsonl");
        if let Ok(line) = serde_json::to_string(&rec) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                let _ = writeln!(f, "{line}");
                let _ = f.sync_all();
            }
        }
        self.media.lock().unwrap().insert(hash.to_string(), meta);
        Ok(())
    }

    /// Media metadata for a stored file addressed by (slug, stored_as) — used where
    /// only the reel item is at hand (no hash).
    pub fn media_meta_for_stored(
        &self,
        slug: &str,
        stored_as: &str,
    ) -> Option<crate::media::MediaMeta> {
        let idx = self.index.lock().unwrap();
        let acct = idx.get(slug)?;
        let hash = acct
            .entries
            .iter()
            .find(|e| e.stored_as == stored_as)
            .map(|e| e.hash.clone())?;
        drop(idx);
        self.media_meta(&hash)
    }

    /// Hashes of live media files that have no stored metadata yet (startup backfill).
    pub fn media_meta_missing(&self) -> Vec<(String, String, String)> {
        let media = self.media.lock().unwrap();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for rec in self.devices_snapshot() {
            for e in self.list(&rec.slug) {
                if !seen.insert(e.hash.clone()) || media.contains_key(&e.hash) {
                    continue;
                }
                if !crate::media::is_media_name(&e.name) {
                    continue;
                }
                out.push((e.hash, rec.slug.clone(), e.stored_as));
            }
        }
        out
    }

    /// Drop media metadata for hashes whose files were purged/forgotten.
    pub fn remove_media_meta(&self, hashes: &[String]) -> usize {
        let mut media = self.media.lock().unwrap();
        let mut n = 0;
        for h in hashes {
            if media.remove(h).is_some() {
                n += 1;
            }
        }
        if n > 0 {
            let path = self.dest.join("media.jsonl");
            let mut out = String::new();
            for (h, meta) in media.iter() {
                if let Ok(line) = serde_json::to_string(&MediaRec {
                    hash: h.clone(),
                    meta: meta.clone(),
                }) {
                    out.push_str(&line);
                    out.push('\n');
                }
            }
            let tmp = self.dest.join("media.jsonl.tmp");
            if std::fs::write(&tmp, out).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        n
    }

    pub fn index_path(&self, slug: &str) -> PathBuf {
        self.device_dir(slug).join("received.jsonl")
    }

    fn validate_credentials(user: &str, password: &str) -> Result<(String, String), LoginError> {
        let name = user.trim();
        let password = password.trim();
        if name.is_empty() || password.is_empty() {
            return Err(LoginError::Invalid);
        }
        if name.chars().count() > 40 || password.len() < 4 || password.len() > 128 {
            return Err(LoginError::Invalid);
        }
        Ok((name.to_string(), password.to_string()))
    }

    /// Create a new account: username + password, one folder per account.
    pub fn register(&self, user: &str, password: &str) -> Result<DeviceLogin, LoginError> {
        let (name, password) = Self::validate_credentials(user, password)?;
        let mut devices = self.devices.lock().unwrap();
        if devices.contains_key(&name) {
            return Err(LoginError::AlreadyExists);
        }
        let base = slugify(&name);
        let mut slug = base.clone();
        let mut n = 2;
        while devices.values().any(|r| r.slug == slug) {
            slug = format!("{}-{}", base, n);
            n += 1;
        }
        let token = new_token();
        let rec = DeviceRecord {
            password: hash_password(&password),
            legacy: false,
            pin: String::new(),
            slug: slug.clone(),
            first_seen: now_human(),
            sessions: vec![sha256_hex(token.as_bytes())],
        };
        devices.insert(name, rec);
        self.save_devices_locked(&devices);
        drop(devices);
        let dir = self.device_dir(&slug);
        let _ = std::fs::create_dir_all(dir.join("files"));
        self.index
            .lock()
            .unwrap()
            .insert(slug.clone(), AcctIndex::default());
        Ok(DeviceLogin {
            slug,
            created: true,
            token,
        })
    }

    /// Log in an existing account by username + password.
    pub fn login(&self, user: &str, password: &str) -> Result<DeviceLogin, LoginError> {
        let (name, password) = Self::validate_credentials(user, password)?;
        let mut devices = self.devices.lock().unwrap();
        match devices.get_mut(&name) {
            Some(rec) => {
                let (ok, upgrade) = verify_password(&password, &rec.password);
                if !ok {
                    return Err(LoginError::WrongPassword);
                }
                if upgrade {
                    // Transparently migrate legacy SHA-256 hashes to Argon2id on successful login.
                    rec.password = hash_password(&password);
                }
                // Cap live sessions per account (oldest first) to keep devices.json bounded.
                while rec.sessions.len() >= MAX_SESSIONS {
                    rec.sessions.remove(0);
                }
                let token = new_token();
                rec.sessions.push(sha256_hex(token.as_bytes()));
                let slug = rec.slug.clone();
                if upgrade || true {
                    self.save_devices_locked(&devices);
                }
                Ok(DeviceLogin {
                    slug,
                    created: false,
                    token,
                })
            }
            None => Err(LoginError::WrongPassword),
        }
    }

    fn save_devices_locked(&self, devices: &HashMap<String, DeviceRecord>) {
        let p = self.devices_file();
        let tmp = p.with_extension("json.tmp");
        if let Ok(s) = serde_json::to_string_pretty(devices) {
            if write_synced(&tmp, s.as_bytes()).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
                sync_dir(p.parent());
            }
        }
    }

    pub fn devices_snapshot(&self) -> Vec<DeviceRecord> {
        self.devices.lock().unwrap().values().cloned().collect()
    }

    pub fn slug_for_device(&self, device: &str) -> Option<String> {
        let d = device.trim();
        let devs = self.devices.lock().unwrap();
        if let Some(r) = devs.get(d) {
            return Some(r.slug.clone());
        }
        // Desktop admin UI addresses accounts by slug (e.g. "alex").
        if devs.values().any(|r| r.slug == d) {
            return Some(d.to_string());
        }
        None
    }

    /// Resolve a bearer token to the account slug it belongs to.
    pub fn slug_for_token(&self, token: &str) -> Option<String> {
        let t = token.trim();
        if t.is_empty() {
            return None;
        }
        let hash = sha256_hex(t.as_bytes());
        let devs = self.devices.lock().unwrap();
        devs.values()
            .find(|r| r.sessions.iter().any(|s| s == &hash))
            .map(|r| r.slug.clone())
    }

    /// Drop one bearer token (logout). Returns true when a session was removed.
    pub fn revoke_token(&self, token: &str) -> bool {
        let hash = sha256_hex(token.trim().as_bytes());
        let mut devs = self.devices.lock().unwrap();
        let mut removed = false;
        for r in devs.values_mut() {
            let before = r.sessions.len();
            r.sessions.retain(|s| s != &hash);
            removed |= r.sessions.len() != before;
        }
        if removed {
            self.save_devices_locked(&devs);
        }
        removed
    }

    pub fn existing_hashes(&self, slug: &str) -> Vec<String> {
        self.index
            .lock()
            .unwrap()
            .get(slug)
            .map(|a| a.hashes.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn pick_final_name(&self, slug: &str, orig: &str, digest: &str) -> String {
        let dir = self.files_dir(slug);
        let mut cand = format!("{}_{}", &digest[..12], orig);
        if dir.join(&cand).exists() {
            cand = format!("{}_{}", &digest[..16], orig);
        }
        cand
    }

    /// Move an already-complete temp file into the device's files dir.
    pub fn record(
        &self,
        slug: &str,
        tmp_path: &Path,
        sha: String,
        name: &str,
        category: &str,
        source: &str,
        size: i64,
        mime: &str,
    ) -> io::Result<RecordResult> {
        let name = safe_filename(name).unwrap_or_else(|| "unnamed".to_string());
        let category = sanitize_label(category, "file");
        let source = sanitize_label(source, "unknown");
        let files_dir = self.files_dir(slug);
        std::fs::create_dir_all(&files_dir)?;

        // Duplicate check: same hash in this account OR in any other account.
        let here = self
            .index
            .lock()
            .unwrap()
            .get(slug)
            .map(|a| a.hashes.contains(&sha))
            .unwrap_or(false);
        if here {
            let existing = self.find_stored_name(slug, &sha).unwrap_or_default();
            self.append_sighting(
                slug,
                &FileEntry {
                    hash: sha.clone(),
                    name: name.clone(),
                    category: category.clone(),
                    source: source.clone(),
                    size,
                    mime: mime.to_string(),
                    received: now_human(),
                    stored_as: existing.clone(),
                    duplicate_of: Some(existing.clone()),
                    duplicate_owner: None,
                },
            );
            let _ = std::fs::remove_file(tmp_path);
            self.bump_dupes(&sha);
            return Ok(RecordResult {
                duplicate: true,
                stored_as: existing,
                hash: sha,
            });
        }
        if let Some((owner, stored)) = self.find_first_copy(&sha) {
            self.append_sighting(
                slug,
                &FileEntry {
                    hash: sha.clone(),
                    name: name.clone(),
                    category: category.clone(),
                    source: source.clone(),
                    size,
                    mime: mime.to_string(),
                    received: now_human(),
                    stored_as: stored.clone(),
                    duplicate_of: Some(stored.clone()),
                    duplicate_owner: Some(owner.clone()),
                },
            );
            let _ = std::fs::remove_file(tmp_path);
            self.bump_dupes(&sha);
            return Ok(RecordResult {
                duplicate: true,
                stored_as: stored,
                hash: sha,
            });
        }

        let meta = crate::media::probe(tmp_path, &name);
        let stored_as = self.pick_final_name(slug, &name, &sha);
        let final_path = files_dir.join(&stored_as);
        if !final_path.exists() {
            if std::fs::rename(tmp_path, &final_path).is_err() {
                // Cross-device or other rename failure: copy then unlink.
                std::fs::copy(tmp_path, &final_path)?;
                let _ = std::fs::remove_file(tmp_path);
            }
            // Bytes must be durable before the index line that references them.
            if let Ok(f) = std::fs::File::open(&final_path) {
                let _ = f.sync_all();
            }
            sync_dir(Some(&files_dir));
        } else {
            let _ = std::fs::remove_file(tmp_path);
        }

        let entry = FileEntry {
            hash: sha.clone(),
            name,
            category,
            source,
            size,
            mime: mime.to_string(),
            received: now_human(),
            stored_as: stored_as.clone(),
            duplicate_of: None,
            duplicate_owner: None,
        };
        let line = serde_json::to_string(&entry).unwrap_or_default();
        let idx_path = self.index_path(slug);
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&idx_path)?;
        writeln!(f, "{}", line)?;
        f.sync_all()?;
        self.index
            .lock()
            .unwrap()
            .entry(slug.to_string())
            .or_default()
            .insert_live(entry);
        if !meta.is_empty() {
            let _ = self.set_media_meta(&sha, meta);
        }
        Ok(RecordResult {
            duplicate: false,
            stored_as,
            hash: sha,
        })
    }

    /// Append a duplicate-sighting line to the account's index (no bytes copied).
    fn append_sighting(&self, slug: &str, entry: &FileEntry) {
        self.index
            .lock()
            .unwrap()
            .entry(slug.to_string())
            .or_default()
            .insert_sighting(entry.clone());
        let path = self.index_path(slug);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(line) = serde_json::to_string(entry) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                let _ = writeln!(f, "{}", line);
                let _ = f.sync_all();
            }
        }
    }

    /// Find the account and stored name of the first copy of `hash` anywhere (in-memory).
    fn find_first_copy(&self, hash: &str) -> Option<(String, String)> {
        let idx = self.index.lock().unwrap();
        let mut best: Option<(String, String, String)> = None;
        for (slug, acct) in idx.iter() {
            if let Some(&i) = acct.by_hash.get(hash) {
                let e = &acct.entries[i];
                if best.as_ref().map(|b| e.received < b.2).unwrap_or(true) {
                    best = Some((slug.clone(), e.stored_as.clone(), e.received.clone()));
                }
            }
        }
        best.map(|(s, n, _)| (s, n))
    }

    fn dupes_path(&self) -> PathBuf {
        self.dest.join("duplicates.json")
    }

    fn bump_dupes(&self, hash: &str) {
        let mut map: HashMap<String, u64> = std::fs::read_to_string(self.dupes_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        *map.entry(hash.to_string()).or_insert(0) += 1;
        if let Ok(s) = serde_json::to_string(&map) {
            let _ = std::fs::write(self.dupes_path(), s);
        }
    }

    /// Grouped duplicate report: one group per hash that arrived more than once
    /// (across accounts or with a different name/source on resend). Uses the in-memory index.
    /// Duplicate groups; `only` restricts to groups where that account has a copy.
    pub fn duplicates(&self) -> Vec<serde_json::Value> {
        self.duplicates_filtered(None)
    }

    pub fn duplicates_for(&self, slug: &str) -> Vec<serde_json::Value> {
        self.duplicates_filtered(Some(slug))
    }

    fn duplicates_filtered(&self, only: Option<&str>) -> Vec<serde_json::Value> {
        let idx = self.index.lock().unwrap();
        // hash -> (first entry + slug, copies with slug)
        struct G {
            first: Option<(String, FileEntry)>,
            copies: Vec<(String, FileEntry)>,
        }
        let mut map: HashMap<String, G> = HashMap::new();
        for (slug, acct) in idx.iter() {
            for e in &acct.entries {
                let g = map.entry(e.hash.clone()).or_insert(G {
                    first: None,
                    copies: vec![],
                });
                if g.first.is_none() {
                    g.first = Some((slug.clone(), e.clone()));
                }
            }
            for e in &acct.sightings {
                let g = map.entry(e.hash.clone()).or_insert(G {
                    first: None,
                    copies: vec![],
                });
                g.copies.push((slug.clone(), e.clone()));
            }
        }
        let mut out: Vec<serde_json::Value> = map.into_iter().filter_map(|(hash, g)| {
            let (first_slug, first) = g.first?;
            if g.copies.is_empty() { return None; }
            if let Some(slug) = only {
                let involved = first_slug == slug || g.copies.iter().any(|(s, _)| s == slug);
                if !involved { return None; }
            }
            let copies: Vec<serde_json::Value> = g.copies.iter().map(|(slug, c)| {
                serde_json::json!({"device": slug, "name": c.name, "source": c.source, "received": c.received})
            }).collect();
            Some(serde_json::json!({
                "hash": hash, "size": first.size, "mime": first.mime,
                "first": {"device": first_slug, "name": first.name, "stored_as": first.stored_as, "received": first.received},
                "copies": copies, "count": copies.len() + 1,
            }))
        }).collect();
        out.sort_by(|a, b| b["count"].as_u64().cmp(&a["count"].as_u64()));
        out
    }

    fn bin_dir(&self) -> PathBuf {
        self.dest.join(".bin")
    }

    fn bin_index_path(&self) -> PathBuf {
        self.bin_dir().join("index.json")
    }

    fn save_bin_locked(&self, bin: &[BinRecord]) {
        let _ = std::fs::create_dir_all(self.bin_dir());
        let tmp = self.bin_dir().join("index.json.tmp");
        if let Ok(s) = serde_json::to_string_pretty(bin) {
            if write_synced(&tmp, s.as_bytes()).is_ok() {
                let _ = std::fs::rename(&tmp, self.bin_index_path());
                sync_dir(Some(&self.bin_dir()));
            }
        }
    }

    fn remove_from_index(&self, slug: &str, stored_as: &str, hash: &str) {
        let idx_path = self.index_path(slug);
        if let Ok(text) = std::fs::read_to_string(&idx_path) {
            let kept: Vec<String> = text
                .lines()
                .filter(|l| {
                    serde_json::from_str::<FileEntry>(l)
                        .map(|e| e.stored_as != stored_as || e.duplicate_of.is_some())
                        .unwrap_or(true)
                })
                .map(|s| s.to_string())
                .collect();
            let _ = std::fs::write(&idx_path, kept.join("\n") + "\n");
        }
        if let Ok(mut idx) = self.index.lock() {
            if let Some(acct) = idx.get_mut(slug) {
                acct.remove_by_stored(stored_as, hash);
            }
        }
    }

    fn add_to_index(&self, slug: &str, entry: &FileEntry) {
        let idx_path = self.index_path(slug);
        if let Some(parent) = idx_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(line) = serde_json::to_string(entry) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&idx_path)
            {
                let _ = writeln!(f, "{}", line);
            }
        }
        self.index
            .lock()
            .unwrap()
            .entry(slug.to_string())
            .or_default()
            .insert_live(entry.clone());
    }

    /// Soft-delete: move a stored file into the bin for 30 days (restorable).
    /// Returns the content hash of the removed file (None when nothing was moved).
    pub fn delete_file(&self, slug: &str, stored_as: &str) -> Option<String> {
        if safe_filename(stored_as).as_deref() != Some(stored_as) {
            return None;
        }
        let entry = self
            .list(slug)
            .into_iter()
            .find(|e| e.stored_as == stored_as)?;
        let path = self.files_dir(slug).join(stored_as);
        let Ok(_meta) = std::fs::metadata(&path) else {
            return None;
        };
        let _ = std::fs::create_dir_all(self.bin_dir());
        let id = format!(
            "{:x}{:x}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            std::process::id()
        );
        let bin_file = format!("{}_{}", id, stored_as);
        let bin_path = self.bin_dir().join(&bin_file);
        let moved = std::fs::rename(&path, &bin_path).is_ok()
            || (std::fs::copy(&path, &bin_path).is_ok() && std::fs::remove_file(&path).is_ok());
        if !moved {
            return None;
        }
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let rec = BinRecord {
            id,
            device: slug.to_string(),
            stored_as: entry.stored_as.clone(),
            name: entry.name.clone(),
            hash: entry.hash.clone(),
            category: entry.category.clone(),
            source: entry.source.clone(),
            size: entry.size,
            mime: entry.mime.clone(),
            received: entry.received.clone(),
            deleted_at: format_unix(now),
            expires_at: format_unix(now + BIN_RETENTION_SECS),
            bin_file,
        };
        self.remove_from_index(slug, stored_as, &entry.hash);
        let mut bin = self.bin.lock().unwrap();
        bin.push(rec);
        self.save_bin_locked(&bin);
        Some(entry.hash)
    }

    /// Bin contents, optionally filtered to one account slug. Purges expired items first.
    pub fn bin_list(&self, slug_filter: Option<&str>) -> Vec<serde_json::Value> {
        let _ = self.purge_expired();
        let bin = self.bin.lock().unwrap();
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        bin.iter()
            .filter(|r| slug_filter.map(|s| r.device == s).unwrap_or(true))
            .map(|r| {
                let left = parse_unix(&r.expires_at).saturating_sub(now);
                let days_left = left.div_ceil(86400);
                serde_json::json!({
                    "id": r.id, "device": r.device, "stored_as": r.stored_as, "name": r.name,
                    "hash": r.hash, "category": r.category, "source": r.source, "size": r.size,
                    "mime": r.mime, "received": r.received, "deleted_at": r.deleted_at,
                    "expires_at": r.expires_at, "days_left": days_left,
                    "bin_file": r.bin_file,
                })
            })
            .collect()
    }

    /// Return (bin_file_path, stored_as) for a bin item id (for inline preview).
    pub fn bin_file(&self, id: &str) -> Option<(PathBuf, String)> {
        let bin = self.bin.lock().unwrap();
        let r = bin.iter().find(|r| r.id == id)?;
        Some((self.bin_dir().join(&r.bin_file), r.stored_as.clone()))
    }

    /// Owner slug of a bin item (authorizes restore/purge/preview).
    pub fn bin_owner(&self, id: &str) -> Option<String> {
        let bin = self.bin.lock().unwrap();
        bin.iter().find(|r| r.id == id).map(|r| r.device.clone())
    }

    /// Restore a bin item back to its account folder. Returns Some(slug) on success.
    pub fn restore_bin(&self, id: &str) -> Option<String> {
        self.restore_bin_entry(id)
            .map(|(slug, _hash, _stored)| slug)
    }

    /// Restore a bin item; returns the restored (slug, hash, stored_as).
    pub fn restore_bin_entry(&self, id: &str) -> Option<(String, String, String)> {
        let _ = self.purge_expired();
        let mut bin = self.bin.lock().unwrap();
        let pos = bin.iter().position(|r| r.id == id)?;
        let rec = bin.remove(pos);
        let src = self.bin_dir().join(&rec.bin_file);
        let files_dir = self.files_dir(&rec.device);
        let _ = std::fs::create_dir_all(&files_dir);
        // Avoid clobbering a file that arrived with the same name meanwhile.
        let mut target_name = rec.stored_as.clone();
        if files_dir.join(&target_name).exists() {
            target_name = format!("{}_{}", &rec.id[..8.min(rec.id.len())], rec.stored_as);
        }
        let dst = files_dir.join(&target_name);
        let moved = std::fs::rename(&src, &dst).is_ok()
            || (std::fs::copy(&src, &dst).is_ok() && std::fs::remove_file(&src).is_ok());
        if !moved {
            bin.push(rec);
            self.save_bin_locked(&bin);
            return None;
        }
        let entry = FileEntry {
            hash: rec.hash.clone(),
            name: rec.name.clone(),
            category: rec.category.clone(),
            source: rec.source.clone(),
            size: rec.size,
            mime: rec.mime.clone(),
            received: rec.received.clone(),
            stored_as: target_name,
            duplicate_of: None,
            duplicate_owner: None,
        };
        let restored = (
            rec.device.clone(),
            rec.hash.clone(),
            entry.stored_as.clone(),
        );
        self.add_to_index(&rec.device, &entry);
        self.save_bin_locked(&bin);
        Some(restored)
    }

    /// Delete a bin item permanently right now. Returns the content hash of the
    /// purged item (None when the id was unknown).
    pub fn purge_bin(&self, id: &str) -> Option<String> {
        let mut bin = self.bin.lock().unwrap();
        let pos = bin.iter().position(|r| r.id == id)?;
        let rec = bin.remove(pos);
        let _ = std::fs::remove_file(self.bin_dir().join(&rec.bin_file));
        self.save_bin_locked(&bin);
        Some(rec.hash)
    }

    /// Permanently remove bin items whose retention window has passed. Returns the
    /// content hashes of the purged items.
    pub fn purge_expired(&self) -> Vec<String> {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut bin = self.bin.lock().unwrap();
        let before = bin.len();
        let mut kept: Vec<BinRecord> = Vec::with_capacity(bin.len());
        let mut purged: Vec<String> = Vec::new();
        for r in bin.drain(..) {
            if parse_unix(&r.expires_at) <= now {
                let _ = std::fs::remove_file(self.bin_dir().join(&r.bin_file));
                purged.push(r.hash);
            } else {
                kept.push(r);
            }
        }
        let removed = before - kept.len();
        *bin = kept;
        if removed > 0 {
            self.save_bin_locked(&bin);
        }
        purged
    }

    /// Enriched account list for the desktop UI.
    pub fn accounts(&self) -> Vec<serde_json::Value> {
        let devices = self.devices.lock().unwrap();
        devices.values().map(|rec| {
            let files = self.list(&rec.slug);
            let bytes: i64 = files.iter().map(|f| f.size).sum();
            serde_json::json!({"device": rec.slug, "folder": self.files_dir(&rec.slug).to_string_lossy(), "count": files.len(), "bytes": bytes})
        }).collect()
    }

    fn find_stored_name(&self, slug: &str, hash: &str) -> Option<String> {
        let idx = self.index.lock().unwrap();
        let acct = idx.get(slug)?;
        acct.by_hash
            .get(hash)
            .and_then(|&i| acct.entries.get(i))
            .map(|e| e.stored_as.clone())
    }

    /// Live files of one account, newest-first (reverse index order), from memory.
    pub fn list(&self, slug: &str) -> Vec<FileEntry> {
        let idx = self.index.lock().unwrap();
        match idx.get(slug) {
            Some(a) => a.entries.iter().rev().cloned().collect(),
            None => Vec::new(),
        }
    }

    /// Page of a list without cloning the whole account: offset from newest.
    pub fn list_page(
        &self,
        slug: &str,
        offset: usize,
        limit: usize,
    ) -> (Vec<FileEntry>, usize, i64) {
        let idx = self.index.lock().unwrap();
        let Some(a) = idx.get(slug) else {
            return (Vec::new(), 0, 0);
        };
        let total = a.entries.len();
        let bytes: i64 = a.bytes as i64;
        let start = offset.min(total);
        let end = if limit == 0 {
            total
        } else {
            (start + limit).min(total)
        };
        let items: Vec<FileEntry> = a
            .entries
            .iter()
            .rev()
            .skip(start)
            .take(end - start)
            .cloned()
            .collect();
        (items, total, bytes)
    }

    // ---------- chunked upload sessions ----------

    pub fn temp_path(&self) -> PathBuf {
        self.dest
            .join(".tmp")
            .join(format!("up-{}.tmp", uuid::Uuid::new_v4()))
    }

    /// Startup consistency check: returns (index entries with missing bytes, bytes on disk not in index).
    pub fn verify_library(&self) -> (usize, usize) {
        let mut missing_bytes = 0usize;
        let mut orphans = 0usize;
        for rec in self.devices_snapshot() {
            let files_dir = self.files_dir(&rec.slug);
            let listed = self.list(&rec.slug);
            let known: HashSet<String> = {
                // read raw index (including entries whose file is missing)
                let mut set = HashSet::new();
                if let Ok(text) = std::fs::read_to_string(self.index_path(&rec.slug)) {
                    for line in text.lines() {
                        if let Ok(e) = serde_json::from_str::<FileEntry>(line) {
                            if e.duplicate_of.is_none() {
                                set.insert(e.stored_as);
                            }
                        }
                    }
                }
                set
            };
            for stored in &known {
                if !files_dir.join(stored).exists() {
                    missing_bytes += 1;
                }
            }
            let _ = listed;
            if let Ok(rd) = std::fs::read_dir(&files_dir) {
                for ent in rd.flatten() {
                    let name = ent.file_name().to_string_lossy().to_string();
                    if !name.starts_with('.') && !known.contains(&name) {
                        orphans += 1;
                    }
                }
            }
        }
        (missing_bytes, orphans)
    }

    /// Number of chunked upload sessions currently in progress (used for graceful stop).
    pub fn active_uploads(&self) -> usize {
        self.sessions.lock().map(|m| m.len()).unwrap_or(0)
    }

    /// Total bytes stored by one account (non-sighting files present on disk).
    pub fn account_bytes(&self, slug: &str) -> u64 {
        self.index
            .lock()
            .unwrap()
            .get(slug)
            .map(|a| a.bytes)
            .unwrap_or(0)
    }

    /// Total bytes stored across all accounts.
    pub fn total_bytes(&self) -> u64 {
        self.devices_snapshot()
            .iter()
            .map(|r| self.account_bytes(&r.slug))
            .sum()
    }

    /// Optional storage cap (bytes, 0 = unlimited), persisted in `<dest>/config.json`.
    pub fn quota_bytes(&self) -> u64 {
        std::fs::read_to_string(self.dest.join("config.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("quota_bytes").and_then(|x| x.as_u64()))
            .unwrap_or(0)
    }

    pub fn set_quota_bytes(&self, bytes: u64) -> std::io::Result<()> {
        let path = self.dest.join("config.json");
        let mut v: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        v["quota_bytes"] = serde_json::json!(bytes);
        std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default())
    }

    /// Per-account byte cap (0 = unlimited), persisted in `<dest>/config.json` as `account_quota_bytes`.
    pub fn account_quota_bytes(&self) -> u64 {
        std::fs::read_to_string(self.dest.join("config.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("account_quota_bytes").and_then(|x| x.as_u64()))
            .unwrap_or(0)
    }

    pub fn set_account_quota_bytes(&self, bytes: u64) -> std::io::Result<()> {
        let path = self.dest.join("config.json");
        let mut v: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        v["account_quota_bytes"] = serde_json::json!(bytes);
        std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default())
    }

    pub fn sweep_tmp(&self) -> usize {
        let mut n = 0;
        if let Ok(rd) = std::fs::read_dir(self.dest.join(".tmp")) {
            for e in rd.flatten() {
                if std::fs::remove_file(e.path()).is_ok() {
                    n += 1;
                }
            }
        }
        n
    }

    /// Append a chunk to an upload session. Idempotent for retried offsets.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_chunk(
        &self,
        slug: &str,
        upload_id: &str,
        offset: u64,
        data: &[u8],
        final_chunk: bool,
        name: &str,
        category: &str,
        source: &str,
        mime: &str,
        declared_size: Option<u64>,
        declared_hash: Option<&str>,
    ) -> io::Result<ChunkOutcome> {
        let key = (slug.to_string(), upload_id.to_string());
        // A retried final chunk after a lost response must return the original
        // completion result instead of starting a fresh session.
        if let Some(fin) = self
            .completed
            .lock()
            .unwrap()
            .get(&key)
            .filter(|f| f.at.elapsed() < std::time::Duration::from_secs(600))
            .cloned()
        {
            return Ok(ChunkOutcome::Finished {
                duplicate: fin.duplicate,
                stored_as: fin.stored_as,
                hash: fin.hash,
                received: fin.received,
            });
        }
        let mut sessions = self.sessions.lock().unwrap();
        if !sessions.contains_key(&key) {
            let tmp = self.temp_path();
            std::fs::write(&tmp, b"")?;
            sessions.insert(
                key.clone(),
                UploadSession {
                    tmp,
                    sha: Sha256::new(),
                    received: 0,
                    seen: false,
                },
            );
        }
        let sess = sessions.get_mut(&key).unwrap();
        let current = sess.received;
        let end = offset.saturating_add(data.len() as u64);

        if offset < current {
            if end <= current {
                // Retried already-written chunk: idempotent no-op.
                if final_chunk && sess.seen {
                    // Already finalized earlier; session still present means it wasn't finished.
                }
                if !final_chunk {
                    return Ok(ChunkOutcome::AlreadyHas { received: current });
                }
                // Final flag on an already-written chunk: rewrite? Only safe if the session
                // was not completed; re-open and rewrite the tail from offset.
                // Fall through to rewrite only when final and end > current is false:
                // if exactly matches and not completed, just finalize.
                if end == current {
                    // Rewind to offset and rewrite this chunk to keep the hash consistent.
                    let tmp = sess.tmp.clone();
                    let mut f = std::fs::OpenOptions::new().write(true).open(&tmp)?;
                    use std::io::{Seek, SeekFrom, Write};
                    f.seek(SeekFrom::Start(offset))?;
                    f.write_all(data)?;
                    f.set_len(end)?;
                    drop(f);
                    // Recompute hash over the whole temp file.
                    let bytes = std::fs::read(&tmp)?;
                    let mut h = Sha256::new();
                    h.update(&bytes);
                    sess.sha = h;
                    sess.received = end;
                } else {
                    return Ok(ChunkOutcome::AlreadyHas { received: current });
                }
            } else {
                // Overlapping retry that extends past what we had: rewrite tail from offset.
                let tmp = sess.tmp.clone();
                let mut f = std::fs::OpenOptions::new().write(true).open(&tmp)?;
                use std::io::{Seek, SeekFrom, Write};
                f.seek(SeekFrom::Start(offset))?;
                f.write_all(data)?;
                f.set_len(end)?;
                drop(f);
                let bytes = std::fs::read(&tmp)?;
                let mut h = Sha256::new();
                h.update(&bytes);
                sess.sha = h;
                sess.received = end;
            }
        } else if offset > current {
            return Ok(ChunkOutcome::OffsetAhead { received: current });
        } else {
            // offset == current: normal append.
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&sess.tmp)?;
            f.write_all(data)?;
            if final_chunk {
                f.sync_all()?;
            }
            sess.sha.update(data);
            sess.received = end;
        }

        let received = sess.received;
        if !final_chunk {
            return Ok(ChunkOutcome::Appended { received });
        }

        // Final chunk: validate, then record.
        let tmp = sess.tmp.clone();
        // Re-hash from disk to be safe (handles any rewrite path).
        let digest = {
            use std::io::Read;
            let mut f = std::fs::File::open(&tmp)?;
            let mut buf = [0u8; 65536];
            let mut h = Sha256::new();
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
            hex(&h.finalize())
        };
        if let Some(size) = declared_size {
            if size != received {
                return Ok(ChunkOutcome::OffsetAhead { received });
            }
        }
        if let Some(h) = declared_hash {
            if !h.is_empty() && !h.eq_ignore_ascii_case(&digest) {
                let _ = std::fs::remove_file(&tmp);
                sessions.remove(&key);
                return Err(io::Error::new(io::ErrorKind::InvalidData, "hash mismatch"));
            }
        }
        let res = self.record(
            slug,
            &tmp,
            digest.clone(),
            name,
            category,
            source,
            received as i64,
            mime,
        )?;
        sessions.remove(&key);
        {
            let mut c = self.completed.lock().unwrap();
            if c.len() > 500 {
                c.retain(|_, v| v.at.elapsed() < std::time::Duration::from_secs(600));
            }
            c.insert(
                key,
                FinishedInfo {
                    duplicate: res.duplicate,
                    stored_as: res.stored_as.clone(),
                    hash: res.hash.clone(),
                    received,
                    at: std::time::Instant::now(),
                },
            );
        }
        Ok(ChunkOutcome::Finished {
            duplicate: res.duplicate,
            stored_as: res.stored_as,
            hash: res.hash,
            received,
        })
    }

    pub fn cancel_upload(&self, slug: &str, upload_id: &str) -> bool {
        let key = (slug.to_string(), upload_id.to_string());
        self.completed.lock().unwrap().remove(&key);
        let sess = self.sessions.lock().unwrap().remove(&key);
        if let Some(s) = sess {
            let _ = std::fs::remove_file(&s.tmp);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("fs-store-test-{}-{}", name, uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn slugify_basic() {
        assert_eq!(slugify("Ashish's S24 🔥"), "ashish-s-s24");
        assert_eq!(slugify("  "), format!("device-{}", &sha256_hex(b"  ")[..8]));
        assert_eq!(
            slugify("अशीष"),
            format!("device-{}", &sha256_hex("अशीष".as_bytes())[..8])
        );
    }

    #[test]
    fn safe_filename_strips_paths() {
        assert_eq!(safe_filename("../a/b:c.jpg").as_deref(), Some("b_c.jpg"));
        assert_eq!(safe_filename("写真.jpg").as_deref(), Some("写真.jpg"));
        assert_eq!(safe_filename(".."), None);
        assert_eq!(safe_filename("C:\\x\\y.pdf").as_deref(), Some("y.pdf"));
    }

    #[test]
    fn register_login_and_collision() {
        let d = tmpdir("login");
        let s = Store::open(d.clone()).unwrap();
        let a = s.register("Phone", "secret1").unwrap();
        assert!(a.created);
        assert_eq!(a.slug, "phone");
        assert_eq!(s.login("Phone", "secret1").unwrap().slug, "phone");
        assert_eq!(
            s.login("Phone", "wrong").unwrap_err(),
            LoginError::WrongPassword
        );
        assert_eq!(
            s.login("Nobody", "secret1").unwrap_err(),
            LoginError::WrongPassword
        );
        assert_eq!(
            s.register("Phone", "other").unwrap_err(),
            LoginError::AlreadyExists
        );
        // Second user whose name slugifies to the same base gets a suffix.
        let b = s.register("phone", "other1").unwrap();
        assert!(b.created);
        assert_ne!(b.slug, a.slug);
        assert!(s.register("", "secret1").is_err());
        assert!(s.register("Phone", "").is_err());
        assert!(s.register("x", "123").is_err());
    }

    #[test]
    fn legacy_pin_records_migrate_to_password() {
        let d = tmpdir("migrate");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("devices.json"),
            r#"{"Samsung S24":{"pin":"4321","slug":"samsung-s24","first_seen":"2026-12-30 00:00:00"}}"#,
        )
        .unwrap();
        let s = Store::open(d.clone()).unwrap();
        assert_eq!(s.login("Samsung S24", "4321").unwrap().slug, "samsung-s24");
        let saved = std::fs::read_to_string(d.join("devices.json")).unwrap();
        assert!(saved.contains("\"password\"") && !saved.contains("\"pin\""));
        // Reopening keeps the migrated account working.
        let s2 = Store::open(d).unwrap();
        assert_eq!(s2.login("Samsung S24", "4321").unwrap().slug, "samsung-s24");
    }

    #[test]
    fn record_dedupe_and_list() {
        let d = tmpdir("record");
        let s = Store::open(d.clone()).unwrap();
        let l = s.register("My Phone", "1234").unwrap();
        let tmp = s.temp_path();
        std::fs::write(&tmp, b"hello photo").unwrap();
        let hash = sha256_hex(b"hello photo");
        let r1 = s
            .record(
                &l.slug,
                &tmp,
                hash.clone(),
                "IMG_1.jpg",
                "camera",
                "DCIM",
                11,
                "image/jpeg",
            )
            .unwrap();
        assert!(!r1.duplicate);
        assert!(s.files_dir(&l.slug).join(&r1.stored_as).exists());
        let tmp2 = s.temp_path();
        std::fs::write(&tmp2, b"hello photo").unwrap();
        let r2 = s
            .record(
                &l.slug,
                &tmp2,
                hash.clone(),
                "Copy.jpg",
                "downloads",
                "DL",
                11,
                "image/jpeg",
            )
            .unwrap();
        assert!(r2.duplicate);
        assert_eq!(r2.stored_as, r1.stored_as);
        assert!(!tmp2.exists());
        let list = s.list(&l.slug);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "IMG_1.jpg");
        assert_eq!(s.existing_hashes(&l.slug), vec![hash]);
    }

    #[test]
    fn chunked_upload_resumable() {
        let d = tmpdir("chunks");
        let s = Store::open(d).unwrap();
        let l = s.register("Chunky", "1111").unwrap();
        let data: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let hash = sha256_hex(&data);
        // Chunk 1
        let o1 = s
            .upload_chunk(
                &l.slug,
                "u1",
                0,
                &data[..400],
                false,
                "a.bin",
                "downloads",
                "DL",
                "application/octet-stream",
                Some(1000),
                Some(&hash),
            )
            .unwrap();
        assert_eq!(o1, ChunkOutcome::Appended { received: 400 });
        // Idempotent retry of chunk 1
        let o1b = s
            .upload_chunk(
                &l.slug,
                "u1",
                0,
                &data[..400],
                false,
                "a.bin",
                "downloads",
                "DL",
                "application/octet-stream",
                Some(1000),
                Some(&hash),
            )
            .unwrap();
        assert_eq!(o1b, ChunkOutcome::AlreadyHas { received: 400 });
        // Jump ahead -> told to rewind
        let oa = s
            .upload_chunk(
                &l.slug,
                "u1",
                600,
                &data[600..800],
                false,
                "a.bin",
                "downloads",
                "DL",
                "",
                Some(1000),
                Some(&hash),
            )
            .unwrap();
        assert_eq!(oa, ChunkOutcome::OffsetAhead { received: 400 });
        // Chunk 2 then final chunk 3
        let o2 = s
            .upload_chunk(
                &l.slug,
                "u1",
                400,
                &data[400..700],
                false,
                "a.bin",
                "downloads",
                "DL",
                "",
                Some(1000),
                Some(&hash),
            )
            .unwrap();
        assert_eq!(o2, ChunkOutcome::Appended { received: 700 });
        let o3 = s
            .upload_chunk(
                &l.slug,
                "u1",
                700,
                &data[700..],
                true,
                "a.bin",
                "downloads",
                "DL",
                "",
                Some(1000),
                Some(&hash),
            )
            .unwrap();
        match o3 {
            ChunkOutcome::Finished {
                duplicate,
                stored_as,
                hash: h,
                received,
            } => {
                assert!(!duplicate);
                assert_eq!(h, hash);
                assert_eq!(received, 1000);
                let on_disk = std::fs::read(s.files_dir(&l.slug).join(&stored_as)).unwrap();
                assert_eq!(on_disk, data);
            }
            other => panic!("expected Finished, got {:?}", other),
        }
        // Retrying the final chunk on the same upload_id returns the cached completion.
        let o4 = s
            .upload_chunk(
                &l.slug,
                "u1",
                0,
                &data,
                true,
                "a.bin",
                "downloads",
                "DL",
                "",
                Some(1000),
                Some(&hash),
            )
            .unwrap();
        assert!(matches!(
            o4,
            ChunkOutcome::Finished {
                duplicate: false,
                ..
            }
        ));
        // A fresh upload_id for the same bytes is recognized as a duplicate.
        let o5 = s
            .upload_chunk(
                &l.slug,
                "u1-new",
                0,
                &data,
                true,
                "a2.bin",
                "downloads",
                "DL",
                "",
                Some(1000),
                Some(&hash),
            )
            .unwrap();
        assert!(matches!(
            o5,
            ChunkOutcome::Finished {
                duplicate: true,
                ..
            }
        ));
    }

    #[test]
    fn cross_account_duplicates_are_reported() {
        let d = tmpdir("dupes");
        let s = Store::open(d.clone()).unwrap();
        let a = s.register("Alice", "pass1234").unwrap();
        let b = s.register("Bob", "pass1234").unwrap();
        let data = b"same photo bytes";
        let h = sha256_hex(data);
        let t1 = s.temp_path();
        std::fs::write(&t1, data).unwrap();
        let r1 = s
            .record(
                &a.slug,
                &t1,
                h.clone(),
                "IMG_1.jpg",
                "camera",
                "DCIM",
                data.len() as i64,
                "image/jpeg",
            )
            .unwrap();
        assert!(!r1.duplicate);
        // Same bytes from Bob's account: no second copy, reported as duplicate.
        let t2 = s.temp_path();
        std::fs::write(&t2, data).unwrap();
        let r2 = s
            .record(
                &b.slug,
                &t2,
                h.clone(),
                "IMG_1_copy.jpg",
                "camera",
                "DCIM",
                data.len() as i64,
                "image/jpeg",
            )
            .unwrap();
        assert!(r2.duplicate);
        assert_eq!(r2.stored_as, r1.stored_as);
        assert!(!b.slug.is_empty());
        assert!(s.list(&b.slug).is_empty(), "no new file in bob's list");
        let groups = s.duplicates();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["count"], 2);
        assert_eq!(groups[0]["first"]["device"], "alice");
        assert_eq!(groups[0]["copies"][0]["device"], "bob");
        // Same account resend under a new name also counts as a sighting.
        let t3 = s.temp_path();
        std::fs::write(&t3, data).unwrap();
        let r3 = s
            .record(
                &a.slug,
                &t3,
                h.clone(),
                "again.jpg",
                "downloads",
                "DL",
                data.len() as i64,
                "image/jpeg",
            )
            .unwrap();
        assert!(r3.duplicate);
        assert_eq!(s.duplicates()[0]["count"], 3);
    }

    #[test]
    fn delete_file_removes_bytes_and_index() {
        let d = tmpdir("delete");
        let s = Store::open(d).unwrap();
        let a = s.register("Del", "pass1234").unwrap();
        let t = s.temp_path();
        std::fs::write(&t, b"to delete").unwrap();
        let r = s
            .record(
                &a.slug,
                &t,
                sha256_hex(b"to delete"),
                "x.txt",
                "file",
                "src",
                9,
                "text/plain",
            )
            .unwrap();
        assert!(s.files_dir(&a.slug).join(&r.stored_as).exists());
        assert!(s.delete_file(&a.slug, &r.stored_as).is_some());
        assert!(!s.files_dir(&a.slug).join(&r.stored_as).exists());
        assert!(s.list(&a.slug).is_empty());
        assert!(s.delete_file(&a.slug, "../etc/passwd").is_none());
    }

    #[test]
    fn delete_moves_to_bin_and_can_be_restored() {
        let d = tmpdir("bin");
        let s = Store::open(d.clone()).unwrap();
        let a = s.register("BinUser", "pass1234").unwrap();
        let t = s.temp_path();
        std::fs::write(&t, b"bin test bytes").unwrap();
        let r = s
            .record(
                &a.slug,
                &t,
                sha256_hex(b"bin test bytes"),
                "keep.txt",
                "files",
                "src",
                14,
                "text/plain",
            )
            .unwrap();
        assert!(s.delete_file(&a.slug, &r.stored_as).is_some());
        assert!(s.list(&a.slug).is_empty(), "not in files after delete");
        assert!(!s.files_dir(&a.slug).join(&r.stored_as).exists());
        let bin = s.bin_list(Some(&a.slug));
        assert_eq!(bin.len(), 1);
        assert_eq!(bin[0]["name"], "keep.txt");
        assert!(bin[0]["days_left"].as_u64().unwrap() >= 29);
        let id = bin[0]["id"].as_str().unwrap().to_string();
        assert_eq!(s.restore_bin(&id), Some(a.slug.clone()));
        let list = s.list(&a.slug);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "keep.txt");
        assert!(s.bin_list(Some(&a.slug)).is_empty());
        assert_eq!(s.duplicates().len(), 0);
    }

    #[test]
    fn bin_purge_removes_permanently() {
        let d = tmpdir("binpurge");
        let s = Store::open(d.clone()).unwrap();
        let a = s.register("PurgeUser", "pass1234").unwrap();
        let t = s.temp_path();
        std::fs::write(&t, b"purge me").unwrap();
        let r = s
            .record(
                &a.slug,
                &t,
                sha256_hex(b"purge me"),
                "gone.txt",
                "files",
                "src",
                8,
                "text/plain",
            )
            .unwrap();
        assert!(s.delete_file(&a.slug, &r.stored_as).is_some());
        let bin = s.bin_list(None);
        let id = bin[0]["id"].as_str().unwrap().to_string();
        let bin_file = bin[0]["bin_file"].as_str().unwrap().to_string();
        assert!(s.dest.join(".bin").join(&bin_file).exists());
        assert!(s.purge_bin(&id).is_some());
        assert!(!s.dest.join(".bin").join(&bin_file).exists());
        assert!(s.bin_list(None).is_empty());
        assert!(s.purge_bin(&id).is_none());
    }

    #[test]
    fn expired_bin_items_are_purged() {
        let d = tmpdir("binexpire");
        let s = Store::open(d.clone()).unwrap();
        let a = s.register("ExpUser", "pass1234").unwrap();
        let t = s.temp_path();
        std::fs::write(&t, b"expire me").unwrap();
        let r = s
            .record(
                &a.slug,
                &t,
                sha256_hex(b"expire me"),
                "old.txt",
                "files",
                "src",
                9,
                "text/plain",
            )
            .unwrap();
        assert!(s.delete_file(&a.slug, &r.stored_as).is_some());
        // Force expiry by rewriting the bin index with a past expires_at.
        {
            let mut bin = s.bin.lock().unwrap();
            bin[0].expires_at = "2020-01-01 00:00:00".into();
            let snapshot = bin.clone();
            s.save_bin_locked(&snapshot);
        }
        assert_eq!(s.purge_expired().len(), 1);
        assert!(s.bin_list(None).is_empty());
    }

    #[test]
    fn chunk_hash_mismatch_fails() {
        let d = tmpdir("badhash");
        let s = Store::open(d).unwrap();
        let l = s.register("Bad", "1111").unwrap();
        let err = s
            .upload_chunk(
                &l.slug,
                "u2",
                0,
                b"data",
                true,
                "a.bin",
                "downloads",
                "DL",
                "",
                Some(4),
                Some(&"0".repeat(64)),
            )
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(!s.cancel_upload(&l.slug, "u2"));
    }

    #[test]
    fn legacy_sha256_password_upgrades_to_argon2_on_login() {
        let s = Store::open(tmpdir("legacy-upgrade")).unwrap();
        let l = s.register("legacy", "secret123").unwrap();
        // Force a legacy hash (simulating pre-Argon2 data).
        let legacy = sha256_hex(b"secret123");
        {
            let mut devs = s.devices.lock().unwrap();
            devs.get_mut("legacy").unwrap().password = legacy.clone();
            s.save_devices_locked(&devs);
        }
        assert_eq!(
            s.login("legacy", "wrong").err(),
            Some(LoginError::WrongPassword)
        );
        let ok = s.login("legacy", "secret123").unwrap();
        assert_eq!(ok.slug, l.slug);
        let now = s
            .devices
            .lock()
            .unwrap()
            .get("legacy")
            .unwrap()
            .password
            .clone();
        assert!(
            now.starts_with("$argon2"),
            "expected argon2 upgrade, got {}",
            now
        );
        assert!(s.login("legacy", "secret123").is_ok());
    }

    #[test]
    fn paged_list_and_memory_index_stay_in_sync() {
        let dir = tmpdir("paging");
        let s = Store::open(dir).unwrap();
        let l = s.register("pager", "secret123").unwrap();
        // Record 5 distinct small files.
        for i in 0..5 {
            let data = format!("file number {i}");
            let tmp = s.temp_path();
            std::fs::write(&tmp, data.as_bytes()).unwrap();
            let hash = sha256_hex(data.as_bytes());
            s.record(
                &l.slug,
                &tmp,
                hash,
                &format!("f{i}.txt"),
                "notes",
                "test",
                data.len() as i64,
                "text/plain",
            )
            .unwrap();
        }
        // list_page newest first: page 1 = 2 items, total 5
        let (page, total, bytes) = s.list_page(&l.slug, 0, 2);
        assert_eq!(total, 5);
        assert_eq!(page.len(), 2);
        assert!(bytes > 0);
        let (page2, _, _) = s.list_page(&l.slug, 2, 2);
        assert_eq!(page2.len(), 2);
        let (page3, _, _) = s.list_page(&l.slug, 4, 2);
        assert_eq!(page3.len(), 1);
        // account_bytes from memory matches list sum
        let sum: u64 = s.list(&l.slug).iter().map(|e| e.size as u64).sum();
        assert_eq!(s.account_bytes(&l.slug), sum);
        // duplicate upload is detected via memory index, account_bytes unchanged
        let data = "file number 0";
        let tmp = s.temp_path();
        std::fs::write(&tmp, data.as_bytes()).unwrap();
        let r = s
            .record(
                &l.slug,
                &tmp,
                sha256_hex(data.as_bytes()),
                "copy.txt",
                "notes",
                "test",
                data.len() as i64,
                "text/plain",
            )
            .unwrap();
        assert!(r.duplicate);
        assert_eq!(s.account_bytes(&l.slug), sum);
        // duplicates() from memory lists the sighting
        let d = s.duplicates();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0]["count"], 2);
        // delete to bin removes from memory index and bytes
        let first = s.list(&l.slug)[0].stored_as.clone();
        assert!(s.delete_file(&l.slug, &first).is_some());
        assert_eq!(s.list(&l.slug).len(), 4);
        assert!(s.account_bytes(&l.slug) < sum);
    }

    #[test]
    fn record_probes_exif_taken_at_from_uploaded_bytes() {
        let d = tmpdir("record-taken");
        let s = Store::open(d.clone()).unwrap();
        let l = s.register("Phone", "secret1").unwrap();
        let mut t: Vec<u8> = Vec::new();
        let u16v = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_le_bytes());
        let u32v = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
        t.extend_from_slice(b"II");
        u16v(&mut t, 42);
        u32v(&mut t, 8);
        u16v(&mut t, 1);
        u16v(&mut t, 0x8769);
        u16v(&mut t, 4);
        u32v(&mut t, 1);
        u32v(&mut t, 26);
        u32v(&mut t, 0);
        u16v(&mut t, 1);
        u16v(&mut t, 0x9003);
        u16v(&mut t, 2);
        u32v(&mut t, 20);
        u32v(&mut t, 44);
        u32v(&mut t, 0);
        let mut dd = b"2025:03:04 05:06:07".to_vec();
        dd.resize(20, 0);
        t.extend_from_slice(&dd);
        let mut jpg = vec![0xFFu8, 0xD8, 0xFF, 0xE1];
        jpg.extend_from_slice(&((t.len() + 8) as u16).to_be_bytes());
        jpg.extend_from_slice(b"Exif\x00\x00");
        jpg.extend_from_slice(&t);
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        let tmp = s.temp_path();
        std::fs::write(&tmp, &jpg).unwrap();
        let h = sha256_hex(&jpg);
        let rr = s
            .record(
                &l.slug,
                &tmp,
                h.clone(),
                "dated.jpg",
                "photo",
                "x",
                jpg.len() as i64,
                "image/jpeg",
            )
            .unwrap();
        let m = s.media_meta(&rr.hash).expect("media meta recorded");
        assert_eq!(m.taken_at.as_deref(), Some("2025-03-04 05:06:07"));
    }

    #[test]
    fn media_meta_persists_last_wins_and_removes() {
        let d = tmpdir("media-meta");
        let s = Store::open(d.clone()).unwrap();
        let meta = crate::media::MediaMeta {
            taken_at: Some("2026-12-23 11:14:51".into()),
            duration_sec: None,
        };
        s.set_media_meta("h1", meta.clone()).unwrap();
        assert_eq!(s.media_meta("h1"), Some(meta.clone()));
        assert_eq!(s.media_meta("missing"), None);
        // empty meta is stored as a tombstone (so backfill does not rescan)
        s.set_media_meta("h2", crate::media::MediaMeta::default())
            .unwrap();
        assert!(s.media_meta("h2").is_some());
        // reopen: persisted
        drop(s);
        let s2 = Store::open(d).unwrap();
        assert_eq!(s2.media_meta("h1"), Some(meta));
        assert!(s2.media_meta("h2").is_some());
        assert!(s2.media_meta_missing().is_empty());
        // remove drops the entry and rewrites the file
        assert_eq!(s2.remove_media_meta(&["h1".to_string()]), 1);
        assert_eq!(s2.media_meta("h1"), None);
        assert!(s2.media_meta("h2").is_some());
    }
}
