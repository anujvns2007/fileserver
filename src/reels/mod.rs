//! Daily memory reels: shared types, pure helpers and the generation engine.

pub mod export;
pub mod music;
pub mod select;
pub mod store;

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use chrono::{FixedOffset, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::search::SearchEngine;
use crate::store::Store;

use select::{bucket_by_day_in, split_themes, subtitle_for, DayMedia};
use store::ReelStore;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Reel {
    pub id: String,
    pub date: String,
    pub title: String,
    pub subtitle: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Geo place key for place-based memory reels ("georgia"); None for daily reels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    /// Human place label ("Tbilisi, Georgia" / "Georgia") for place reels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place_label: Option<String>,
    /// Person name (display) for person memory reels ("Anuj's memories").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    #[serde(default)]
    pub items: Vec<ReelItem>,
    pub audio: Option<ReelAudio>,
    pub created_at: String,
    pub status: String,
    pub mp4: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ReelItem {
    pub device: String,
    pub stored_as: String,
    pub name: String,
    pub kind: String,
    pub mime: String,
    pub size: i64,
    #[serde(default)]
    pub start_sec: Option<f32>,
    /// Server-probed media duration in seconds (videos), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<f32>,
    #[serde(default)]
    pub caption: Option<String>,
    pub added_by: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ReelAudio {
    pub source: String,
    pub sha: String,
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    pub sha_file: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MemRemoved {
    pub device: String,
    pub stored_as: String,
    pub at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Memory {
    #[serde(default)]
    pub removed: Vec<MemRemoved>,
    #[serde(default)]
    pub saved: HashMap<String, u32>,
    #[serde(default)]
    pub used: HashMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ReelsConfig {
    #[serde(default = "d_true")]
    pub enabled: bool,
    #[serde(default = "d_per_day")]
    pub per_day: u8,
    #[serde(default = "d_true")]
    pub allow_online_music: bool,
    #[serde(default)]
    pub music_sources: Vec<String>,
    #[serde(default)]
    pub export_mp4_auto: bool,
    #[serde(default)]
    pub tz_offset_hours: Option<i32>,
}

fn d_true() -> bool {
    true
}
fn d_per_day() -> u8 {
    3
}

impl Default for ReelsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            per_day: 3,
            allow_online_music: true,
            music_sources: Vec::new(),
            export_mp4_auto: false,
            tz_offset_hours: None,
        }
    }
}

impl ReelsConfig {
    pub fn normalized(mut self) -> ReelsConfig {
        self.per_day = self.per_day.clamp(2, 3);
        self
    }
}

/// Local calendar day ("YYYY-MM-DD") of a UTC `received` timestamp.
pub fn local_day(received_utc: &str, offset_hours: Option<i32>) -> String {
    let Ok(naive) = NaiveDateTime::parse_from_str(received_utc, "%Y-%m-%d %H:%M:%S") else {
        return received_utc.get(..10).unwrap_or("").to_string();
    };
    match offset_hours.and_then(|h| FixedOffset::east_opt(h * 3600)) {
        Some(off) => off.from_utc_datetime(&naive).format("%Y-%m-%d").to_string(),
        None => Local
            .from_utc_datetime(&naive)
            .format("%Y-%m-%d")
            .to_string(),
    }
}

/// Filename/id-safe lowercase ascii slug; empty or non-ASCII falls back to "day".
pub fn slugify_tag(s: &str) -> String {
    let mut out = String::new();
    let mut sep = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            if sep && !out.is_empty() {
                out.push('-');
            }
            sep = false;
            out.push(c.to_ascii_lowercase());
        } else {
            sep = true;
        }
    }
    out.truncate(24);
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "day".to_string()
    } else {
        out
    }
}

/// Display form of a place label for a reel title ("Georgia" / "Tbilisi, Georgia").
fn display_place(label: &str) -> String {
    let mut c = label.chars();
    match c.next() {
        Some(f) => format!("{}{}", f.to_uppercase(), c.as_str()),
        None => String::new(),
    }
}

pub fn weekday_name(date: &str) -> String {
    match NaiveDate::parse_from_str(date, "%Y-%m-%d") {
        Ok(d) => d.format("%A").to_string(),
        Err(_) => String::new(),
    }
}

pub fn kind_of(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "heic" | "heif" => {
            "photo"
        }
        "mp4" | "m4v" | "mov" | "webm" | "mkv" => "video",
        _ => "other",
    }
}

const WORKER_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MAX_ITEMS: usize = 12;

/// Today's calendar day ("YYYY-MM-DD") at the configured offset, or server-local
/// when no offset is configured.
pub fn today_local(offset_hours: Option<i32>) -> String {
    match offset_hours.and_then(|h| FixedOffset::east_opt(h * 3600)) {
        Some(off) => Utc::now()
            .with_timezone(&off)
            .format("%Y-%m-%d")
            .to_string(),
        None => Local::now().date_naive().format("%Y-%m-%d").to_string(),
    }
}

/// Today's server-local calendar day ("YYYY-MM-DD").
pub fn local_today() -> String {
    today_local(None)
}

const KEEP_DAYS: i64 = 30;

fn now_utc_human() -> String {
    Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Background generation worker and the entry points the HTTP API calls.
pub struct ReelsEngine {
    rstore: ReelStore,
    store: Arc<Store>,
    reels_dir: PathBuf,
    assets_dir: Option<PathBuf>,
    search: Option<Arc<SearchEngine>>,
    notify: (Mutex<bool>, Condvar),
    last_generated: Mutex<Option<String>>,
    worker_alive: AtomicBool,
}

impl ReelsEngine {
    pub fn new(
        reels_dir: &Path,
        dest: &Path,
        store: Arc<Store>,
        search: Option<Arc<SearchEngine>>,
        assets_dir: Option<PathBuf>,
    ) -> io::Result<Arc<Self>> {
        let rstore = ReelStore::open(reels_dir, dest)?;
        let engine = Arc::new(ReelsEngine {
            rstore,
            store,
            reels_dir: reels_dir.to_path_buf(),
            assets_dir,
            search,
            notify: (Mutex::new(false), Condvar::new()),
            last_generated: Mutex::new(None),
            worker_alive: AtomicBool::new(true),
        });
        let worker = Arc::clone(&engine);
        std::thread::Builder::new()
            .name("reels-worker".into())
            .spawn(move || {
                struct Mark(Arc<ReelsEngine>);
                impl Drop for Mark {
                    fn drop(&mut self) {
                        self.0.worker_alive.store(false, Ordering::SeqCst);
                    }
                }
                let _mark = Mark(Arc::clone(&worker));
                loop {
                    let (lock, cv) = &worker.notify;
                    let flag = lock.lock().unwrap_or_else(|p| p.into_inner());
                    let (mut flag, timed_out) = if *flag {
                        (flag, false)
                    } else {
                        match cv.wait_timeout(flag, WORKER_INTERVAL) {
                            Ok((g, r)) => (g, r.timed_out()),
                            Err(p) => {
                                let (g, r) = p.into_inner();
                                (g, r.timed_out())
                            }
                        }
                    };
                    let woken = *flag || timed_out;
                    *flag = false;
                    drop(flag);
                    if woken {
                        let cfg = worker.config();
                        if cfg.enabled {
                            let w = Arc::clone(&worker);
                            let res =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    w.generate_once(&today_local(cfg.tz_offset_hours));
                                }));
                            if res.is_err() {
                                eprintln!("reels: worker generation panicked; continuing");
                            }
                        }
                    }
                }
            })?;
        Ok(engine)
    }

    pub fn notify_uploaded(&self) {
        let (lock, cv) = &self.notify;
        *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
        cv.notify_all();
    }

    pub fn generate_now(self: &Arc<Self>, today: &str) -> usize {
        self.generate_once(today)
    }

    pub fn generate_once(self: &Arc<Self>, today: &str) -> usize {
        let mut media = Vec::new();
        for dev in self.store.devices_snapshot() {
            for entry in self.store.list(&dev.slug) {
                // `list` yields live entries only; duplicates/documents are filtered anyway.
                if entry.duplicate_of.is_some() || kind_of(&entry.name) == "other" {
                    continue;
                }
                let taken_at = self.store.media_meta(&entry.hash).and_then(|m| m.taken_at);
                media.push(DayMedia {
                    device: dev.slug.clone(),
                    entry,
                    taken_at,
                });
            }
        }
        let cfg = self.config();
        let now = Local::now().naive_local();
        // EXIF taken day when inside the retention window, else the upload day.
        let bucket = bucket_by_day_in(&media, cfg.tz_offset_hours, Some(today), KEEP_DAYS);
        let tags_for = |hash: &str, _name: &str| -> Vec<String> {
            self.search
                .as_ref()
                .map(|s| s.tags_for_hash(hash))
                .unwrap_or_default()
        };
        // Daily theme splitting ignores place tokens: places get their own rolling
        // memory reels (generate_place_reels) instead of a same-day duplicate.
        let daily_tags_for = |hash: &str, name: &str| -> Vec<String> {
            let place_tokens = self
                .search
                .as_ref()
                .map(|s| s.place_tag_tokens(hash))
                .unwrap_or_default();
            tags_for(hash, name)
                .into_iter()
                .filter(|t| !place_tokens.contains(&t.to_lowercase()))
                .collect()
        };
        let mut published: Vec<String> = Vec::new();
        let mut changed_ids: Vec<String> = Vec::new();
        let existing = self.rstore.list(None);
        // Only regenerate days still inside the 30-day retention window.
        let cutoff = NaiveDate::parse_from_str(today, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.checked_sub_signed(chrono::Duration::days(KEEP_DAYS)));
        for (day, items) in bucket {
            if let Some(cutoff) = cutoff {
                let in_window = NaiveDate::parse_from_str(&day, "%Y-%m-%d")
                    .map(|d| d >= cutoff)
                    .unwrap_or(true);
                if !in_window {
                    continue;
                }
            }
            let kept: Vec<DayMedia> = items
                .into_iter()
                .filter(|d| !self.rstore.is_removed(&d.device, &d.entry.stored_as, now))
                .collect();
            let fresh: Vec<DayMedia> = kept
                .iter()
                .filter(|d| !self.rstore.used_recently_except(&d.entry.hash, &day))
                .cloned()
                .collect();
            let chosen = if fresh.len() >= 4 { fresh } else { kept };
            let saved = self.rstore.saved_counts();
            let day_existing: Vec<&Reel> = existing.iter().filter(|r| r.date == day).collect();
            let mut day_ids: Vec<String> = Vec::new();
            for mut d in split_themes(&day, &chosen, &daily_tags_for, cfg.per_day, MAX_ITEMS) {
                // R14: saved items move to the front of the reel (highest count first, then
                // original order); the chosen set is unchanged.
                d.items.sort_by(|a, b| {
                    let count = |m: &DayMedia| saved.get(&m.entry.hash).copied().unwrap_or(0);
                    count(b).cmp(&count(a))
                });
                let items: Vec<ReelItem> = d
                    .items
                    .iter()
                    .map(|m| ReelItem {
                        device: m.device.clone(),
                        stored_as: m.entry.stored_as.clone(),
                        name: m.entry.name.clone(),
                        kind: kind_of(&m.entry.name).to_string(),
                        mime: m.entry.mime.clone(),
                        size: m.entry.size,
                        start_sec: None,
                        duration_sec: self
                            .store
                            .media_meta(&m.entry.hash)
                            .and_then(|x| x.duration_sec),
                        caption: tags_for(&m.entry.hash, &m.entry.name).first().cloned(),
                        added_by: "auto".into(),
                    })
                    .collect();
                day_ids.push(d.id.clone());
                published.push(d.id.clone());
                // Stable for a day: an identical reel already published is left untouched
                // (created_at / status / mp4 / audio).
                if day_existing
                    .iter()
                    .any(|r| r.id == d.id && store::same_items(&r.items, &items))
                {
                    continue;
                }
                let n_photos = d
                    .items
                    .iter()
                    .filter(|m| kind_of(&m.entry.name) == "photo")
                    .count();
                let n_videos = d
                    .items
                    .iter()
                    .filter(|m| kind_of(&m.entry.name) == "video")
                    .count();
                let hashes: Vec<String> = d.items.iter().map(|m| m.entry.hash.clone()).collect();
                self.rstore.upsert(Reel {
                    id: d.id.clone(),
                    date: d.date.clone(),
                    title: d.title,
                    subtitle: subtitle_for(n_photos, n_videos),
                    tags: d.tags,
                    place: None,
                    place_label: None,
                    person: None,
                    items,
                    audio: None,
                    created_at: now_utc_human(),
                    status: "ready".into(),
                    mp4: None,
                });
                self.rstore.mark_used(&hashes, &day);
                changed_ids.push(d.id);
            }
            // Regeneration replaces the day's set; days that now yield no reel lose theirs.
            self.rstore.retain_day(&day, &day_ids);
        }
        // Place memory reels ("Georgia memories"): every place with at least
        // PLACE_MIN_ITEMS media gets one rolling reel (id `place-<key>`), refreshed
        // from all media in that place regardless of the upload day.
        let place_ids = self.generate_place_reels(&media, &existing, now);
        let person_ids = self.generate_person_reels(&media, &existing, now);
        let mut rolling_ids = place_ids;
        rolling_ids.extend(person_ids);
        self.rstore.retain_rolling_reels(&rolling_ids);
        self.rstore.prune(today);
        *self
            .last_generated
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(now_utc_human());
        if cfg.export_mp4_auto && export::ffmpeg_available() {
            for id in &changed_ids {
                let _ = self.start_export(id);
            }
        }
        published.len()
    }

    /// Rolling place reels ("Georgia memories"): group live media by geo place,
    /// keep places with at least PLACE_MIN_ITEMS, publish one reel per place with
    /// id `place-<key>` dated today (so it stays in the 30-day serve window and is
    /// refreshed daily). Items are picked with the same deterministic selection as
    /// daily themes, newest first, capped at MAX_ITEMS.
    fn generate_place_reels(
        &self,
        media: &[DayMedia],
        existing: &[Reel],
        now: NaiveDateTime,
    ) -> Vec<String> {
        const PLACE_MIN_ITEMS: usize = 4;
        let Some(search) = self.search.as_ref() else {
            return Vec::new();
        };
        let mut by_place: HashMap<String, (String, Vec<DayMedia>)> = HashMap::new();
        for m in media {
            let Some(p) = search.geo_place_for(&m.entry.hash) else {
                continue;
            };
            let e = by_place.entry(p.key.clone()).or_insert_with(|| {
                (
                    p.country
                        .clone()
                        .or(Some(p.label.clone()))
                        .unwrap_or_default(),
                    Vec::new(),
                )
            });
            e.1.push(m.clone());
        }
        let saved = self.rstore.saved_counts();
        let today = now.format("%Y-%m-%d").to_string();
        let mut ids = Vec::new();
        let mut place_keys: Vec<String> = by_place.keys().cloned().collect();
        place_keys.sort();
        for key in place_keys {
            let (label, items) = &by_place[&key];
            if items.len() < PLACE_MIN_ITEMS {
                continue;
            }
            let id = format!("place-{}", key);
            let mut sorted = items.clone();
            sorted.sort_by(|a, b| {
                select::media_time(b)
                    .cmp(select::media_time(a))
                    .then_with(|| a.entry.hash.cmp(&b.entry.hash))
            });
            let mut seen = HashSet::new();
            sorted.retain(|m| seen.insert(m.entry.hash.clone()));
            let picked = select::select_items(&sorted, &format!("{id}:{today}"), MAX_ITEMS);
            // Saved items move to the front (highest count first, then original order).
            let mut picked = picked;
            picked.sort_by(|a, b| {
                let count = |m: &DayMedia| saved.get(&m.entry.hash).copied().unwrap_or(0);
                count(b).cmp(&count(a))
            });
            let reel_items: Vec<ReelItem> = picked
                .iter()
                .map(|m| ReelItem {
                    device: m.device.clone(),
                    stored_as: m.entry.stored_as.clone(),
                    name: m.entry.name.clone(),
                    kind: kind_of(&m.entry.name).to_string(),
                    mime: m.entry.mime.clone(),
                    size: m.entry.size,
                    start_sec: None,
                    duration_sec: self
                        .store
                        .media_meta(&m.entry.hash)
                        .and_then(|x| x.duration_sec),
                    caption: search.geo_place_for(&m.entry.hash).map(|p| p.label),
                    added_by: "auto".into(),
                })
                .collect();
            let n_photos = picked
                .iter()
                .filter(|m| kind_of(&m.entry.name) == "photo")
                .count();
            let n_videos = picked
                .iter()
                .filter(|m| kind_of(&m.entry.name) == "video")
                .count();
            let title = format!("{} memories", display_place(label));
            // Stable per day: identical items already published are left untouched.
            if existing
                .iter()
                .any(|r| r.id == id && r.date == today && store::same_items(&r.items, &reel_items))
            {
                ids.push(id);
                continue;
            }
            let hashes: Vec<String> = picked.iter().map(|m| m.entry.hash.clone()).collect();
            self.rstore.upsert(Reel {
                id: id.clone(),
                date: today.clone(),
                title,
                subtitle: subtitle_for(n_photos, n_videos),
                tags: vec![key.clone()],
                place: Some(key.clone()),
                place_label: Some(label.clone()),
                person: None,
                items: reel_items,
                audio: None,
                created_at: now_utc_human(),
                status: "ready".into(),
                mp4: None,
            });
            let _ = hashes;
            ids.push(id);
        }
        ids
    }

    /// Rolling person reels ("Anuj's memories"): group live media by named face
    /// (explicit tag or recognized person), keep people with at least
    /// PERSON_MIN_ITEMS photos, publish id `person-<slug>` dated today. Only
    /// photos/videos where the person appears are included.
    fn generate_person_reels(
        &self,
        media: &[DayMedia],
        existing: &[Reel],
        now: NaiveDateTime,
    ) -> Vec<String> {
        const PERSON_MIN_ITEMS: usize = 4;
        let Some(search) = self.search.as_ref() else {
            return Vec::new();
        };
        let by_hash: HashMap<&str, &DayMedia> =
            media.iter().map(|m| (m.entry.hash.as_str(), m)).collect();
        let saved = self.rstore.saved_counts();
        let today = now.format("%Y-%m-%d").to_string();
        let mut ids = Vec::new();
        for (name, hashes) in search.people_hashes() {
            // Dedupe by hash, keep media that is live in this family library.
            let mut seen = HashSet::new();
            let mut items: Vec<DayMedia> = hashes
                .iter()
                .filter(|h| seen.insert((*h).clone()))
                .filter_map(|h| by_hash.get(h.as_str()).map(|m| (*m).clone()))
                .collect();
            if items.len() < PERSON_MIN_ITEMS {
                continue;
            }
            let slug = slugify_tag(&name);
            let id = format!("person-{}", slug);
            items.sort_by(|a, b| {
                select::media_time(b)
                    .cmp(select::media_time(a))
                    .then_with(|| a.entry.hash.cmp(&b.entry.hash))
            });
            let mut picked = select::select_items(&items, &format!("{id}:{today}"), MAX_ITEMS);
            picked.sort_by(|a, b| {
                let count = |m: &DayMedia| saved.get(&m.entry.hash).copied().unwrap_or(0);
                count(b).cmp(&count(a))
            });
            let reel_items: Vec<ReelItem> = picked
                .iter()
                .map(|m| ReelItem {
                    device: m.device.clone(),
                    stored_as: m.entry.stored_as.clone(),
                    name: m.entry.name.clone(),
                    kind: kind_of(&m.entry.name).to_string(),
                    mime: m.entry.mime.clone(),
                    size: m.entry.size,
                    start_sec: None,
                    duration_sec: self
                        .store
                        .media_meta(&m.entry.hash)
                        .and_then(|x| x.duration_sec),
                    caption: Some(name.clone()),
                    added_by: "auto".into(),
                })
                .collect();
            let n_photos = picked
                .iter()
                .filter(|m| kind_of(&m.entry.name) == "photo")
                .count();
            let n_videos = picked
                .iter()
                .filter(|m| kind_of(&m.entry.name) == "video")
                .count();
            let title = format!("{}'s memories", name);
            // Stable per day: identical items already published are left untouched.
            if existing
                .iter()
                .any(|r| r.id == id && r.date == today && store::same_items(&r.items, &reel_items))
            {
                ids.push(id);
                continue;
            }
            self.rstore.upsert(Reel {
                id: id.clone(),
                date: today.clone(),
                title,
                subtitle: subtitle_for(n_photos, n_videos),
                tags: vec![slug],
                place: None,
                place_label: None,
                person: Some(name.clone()),
                items: reel_items,
                audio: None,
                created_at: now_utc_human(),
                status: "ready".into(),
                mp4: None,
            });
            ids.push(id);
        }
        ids
    }

    pub fn status(&self) -> serde_json::Value {
        let cfg = self.config();
        let today = today_local(cfg.tz_offset_hours);
        let reels_today = self
            .rstore
            .list(None)
            .iter()
            .filter(|r| r.date == today)
            .count();
        let last_generated = self
            .last_generated
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        serde_json::json!({
            "ok": true,
            "enabled": cfg.enabled,
            "last_generated": last_generated,
            "reels_today": reels_today,
            "ffmpeg": export::ffmpeg_available(),
            "worker_alive": self.worker_alive.load(Ordering::SeqCst),
            "per_day": cfg.per_day,
        })
    }

    pub fn config(&self) -> ReelsConfig {
        self.rstore.config()
    }

    pub fn set_config(&self, cfg: ReelsConfig) {
        self.rstore.set_config(cfg);
        self.notify_uploaded();
    }

    pub fn reels_dir(&self) -> &Path {
        &self.reels_dir
    }

    pub fn reels_store(&self) -> &ReelStore {
        &self.rstore
    }

    pub fn assets_dir(&self) -> Option<&Path> {
        self.assets_dir.as_deref()
    }

    /// Render `<reels_dir>/<id>/reel.mp4` on a background thread; returns at once
    /// with status `rendering`, which flips to `ready` or `failed` when done.
    pub fn start_export(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let reel = self.rstore.get(id).ok_or_else(|| "not found".to_string())?;
        if !export::ffmpeg_available() {
            return Err("ffmpeg not installed".into());
        }
        let media: Vec<(PathBuf, &str, Option<f32>)> = reel
            .items
            .iter()
            .filter_map(|it| {
                let p = self.store.files_dir(&it.device).join(&it.stored_as);
                p.is_file().then(|| {
                    let kind = if it.kind == "video" { "video" } else { "photo" };
                    let duration = it.duration_sec.or_else(|| {
                        self.store
                            .media_meta_for_stored(&it.device, &it.stored_as)
                            .and_then(|m| m.duration_sec)
                    });
                    (p, kind, duration)
                })
            })
            .collect();
        if media.is_empty() {
            return Err("no live media".into());
        }
        let audio = reel.audio.as_ref().and_then(|a| self.resolve_audio(a));
        let out = self.reels_dir.join(&reel.id).join("reel.mp4");
        let me = Arc::clone(self);
        let tid = reel.id.clone();
        // Spawn first so a failed spawn cannot leave the reel stuck in "rendering".
        std::thread::Builder::new()
            .name("reels-export".into())
            .spawn(
                move || match export::export_mp4(&reel, &media, audio.as_deref(), &out) {
                    Ok(()) => {
                        me.rstore.set_status(&tid, "ready", Some("reel.mp4".into()));
                    }
                    Err(e) => {
                        eprintln!("reels: export {tid} failed: {e}");
                        me.rstore.set_status(&tid, "failed", None);
                    }
                },
            )
            .map_err(|e| format!("spawn failed: {e}"))?;
        self.rstore.set_status(id, "rendering", None);
        Ok(())
    }

    /// Online audio lives in `<reels>/audio/<sha_file>`; library audio is an
    /// uploaded file matched by `stored_as` (sha_file) then by hash.
    fn resolve_audio(&self, a: &ReelAudio) -> Option<PathBuf> {
        let safe =
            |name: &str| !name.is_empty() && !name.contains(['/', '\\']) && !name.contains("..");
        if a.source == "online" {
            if !safe(&a.sha_file) {
                return None;
            }
            let p = self.reels_dir.join("audio").join(&a.sha_file);
            return p.is_file().then_some(p);
        }
        let mut by_hash = None;
        for dev in self.store.devices_snapshot() {
            for e in self.store.list(&dev.slug) {
                let p = self.store.files_dir(&dev.slug).join(&e.stored_as);
                if safe(&a.sha_file)
                    && e.stored_as == a.sha_file
                    && (a.sha.is_empty() || e.hash == a.sha)
                    && p.is_file()
                {
                    return Some(p);
                }
                if by_hash.is_none() && !a.sha.is_empty() && e.hash == a.sha && p.is_file() {
                    by_hash = Some(p);
                }
            }
        }
        by_hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Local, TimeZone, Utc};

    #[test]
    fn local_day_fixed_offsets() {
        assert_eq!(local_day("2026-12-31 20:30:00", Some(5)), "2027-01-01");
        assert_eq!(local_day("2026-12-31 20:30:00", Some(0)), "2026-12-31");
        assert_eq!(local_day("2026-12-31 20:30:00", Some(-5)), "2026-12-31");
    }

    #[test]
    fn local_day_server_local() {
        let expected = Utc
            .with_ymd_and_hms(2026, 12, 31, 20, 30, 0)
            .unwrap()
            .with_timezone(&Local)
            .format("%Y-%m-%d")
            .to_string();
        assert_eq!(local_day("2026-12-31 20:30:00", None), expected);
    }

    #[test]
    fn slugify_basics() {
        assert_eq!(slugify_tag("Beach trip!!"), "beach-trip");
        assert_eq!(slugify_tag(""), "day");
        assert_eq!(slugify_tag("海边日落"), "day");
        assert_eq!(slugify_tag("a/b c"), "a-b-c");
    }

    #[test]
    fn slugify_caps_length() {
        let s = slugify_tag(&"a".repeat(40));
        assert_eq!(s.len(), 24);
        let s = slugify_tag(&format!("{} b", "a".repeat(23)));
        assert_eq!(s, "a".repeat(23));
    }

    #[test]
    fn weekday_name_works() {
        assert_eq!(weekday_name("2026-12-31"), "Thursday");
    }

    #[test]
    fn kind_of_extensions() {
        assert_eq!(kind_of("a.jpg"), "photo");
        assert_eq!(kind_of("a.MP4"), "video");
        assert_eq!(kind_of("a.mp4"), "video");
        assert_eq!(kind_of("a.pdf"), "other");
    }

    #[test]
    fn config_normalized_clamps_per_day() {
        let c = ReelsConfig {
            per_day: 9,
            ..Default::default()
        }
        .normalized();
        assert_eq!(c.per_day, 3);
        let c = ReelsConfig {
            per_day: 1,
            ..Default::default()
        }
        .normalized();
        assert_eq!(c.per_day, 2);
    }

    #[test]
    fn config_serde_defaults() {
        let c: ReelsConfig = serde_json::from_str("{}").unwrap();
        assert!(c.enabled);
        assert_eq!(c.per_day, 3);
        assert!(c.allow_online_music);
        assert!(c.music_sources.is_empty());
        assert!(!c.export_mp4_auto);
        assert_eq!(c.tz_offset_hours, None);
    }

    // --- engine -------------------------------------------------------------

    use crate::store::sha256_hex;

    fn record_bytes(store: &Store, slug: &str, name: &str, mime: &str, bytes: &[u8]) -> String {
        let tmp = store.temp_path();
        std::fs::write(&tmp, bytes).unwrap();
        let sha = sha256_hex(bytes);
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

    fn record_photos(store: &Store, slug: &str, n: usize) -> Vec<String> {
        (0..n)
            .map(|i| {
                record_bytes(
                    store,
                    slug,
                    &format!("p{i}.jpg"),
                    "image/jpeg",
                    format!("photo-bytes-{i}").as_bytes(),
                )
            })
            .collect()
    }

    fn engine() -> (tempfile::TempDir, Arc<Store>, Arc<ReelsEngine>, String) {
        let td = tempfile::tempdir().unwrap();
        let dest = td.path().join("dest");
        let store = Arc::new(Store::open(dest.clone()).unwrap());
        let login = store.register("Phone", "secret1").unwrap();
        let eng =
            ReelsEngine::new(&dest.join("reels"), &dest, Arc::clone(&store), None, None).unwrap();
        (td, store, eng, login.slug)
    }

    fn sample_reel() -> Reel {
        Reel {
            id: "2026-12-31-day".into(),
            date: "2026-12-31".into(),
            title: "Thursday · 5 memories".into(),
            subtitle: "5 photos".into(),
            tags: vec![],
            place: None,
            place_label: None,
            person: None,
            items: vec![],
            audio: None,
            created_at: "2026-12-31 00:00:00".into(),
            status: "ready".into(),
            mp4: None,
        }
    }

    #[test]
    fn saved_item_moves_to_front_on_regeneration() {
        let (_td, store, eng, slug) = engine();
        record_photos(&store, &slug, 5);
        let today = local_today();
        assert_eq!(eng.generate_once(&today), 1);
        let r0 = eng.reels_store().list(None).remove(0);
        let originally_first = r0.items[0].stored_as.clone();
        // Pick an item that was not first; save it 3 times (R14).
        let target = r0
            .items
            .iter()
            .find(|it| it.stored_as != originally_first)
            .unwrap()
            .clone();
        let hash = store
            .list(&slug)
            .into_iter()
            .find(|e| e.stored_as == target.stored_as)
            .unwrap()
            .hash;
        eng.reels_store().record_save(&hash);
        eng.reels_store().record_save(&hash);
        eng.reels_store().record_save(&hash);
        assert_eq!(eng.generate_once(&today), 1);
        let r1 = eng.reels_store().get(&r0.id).unwrap();
        assert_eq!(r1.items.len(), 5);
        assert_eq!(r1.items[0].stored_as, target.stored_as);
        assert!(r1.items.iter().any(|it| it.stored_as == originally_first));
    }

    #[test]
    fn generate_once_publishes_day_reel() {
        let (_td, store, eng, slug) = engine();
        record_photos(&store, &slug, 5);
        let today = local_today();
        assert_eq!(eng.generate_once(&today), 1);
        let reels = eng.reels_store().list(None);
        assert_eq!(reels.len(), 1);
        let r = &reels[0];
        assert_eq!(r.id, format!("{today}-day"));
        assert_eq!(r.date, today);
        assert_eq!(r.status, "ready");
        assert!(r.mp4.is_none());
        assert!(r.audio.is_none());
        assert!(r.tags.is_empty());
        assert_eq!(r.title, format!("{} · 5 memories", weekday_name(&today)));
        assert_eq!(r.subtitle, "5 photos");
        assert_eq!(r.created_at.len(), 19);
        assert_eq!(r.items.len(), 5);
        for it in &r.items {
            assert_eq!(it.device, slug);
            assert_eq!(it.kind, "photo");
            assert_eq!(it.mime, "image/jpeg");
            assert_eq!(it.added_by, "auto");
            assert!(it.start_sec.is_none());
            assert!(it.caption.is_none());
            assert!(it.size > 0);
        }
    }

    #[test]
    fn removed_item_is_excluded_on_regeneration() {
        let (_td, store, eng, slug) = engine();
        record_photos(&store, &slug, 5);
        let today = local_today();
        assert_eq!(eng.generate_once(&today), 1);
        let r0 = eng.reels_store().list(None).remove(0);
        let victim = r0.items[0].clone();
        let removed = eng
            .reels_store()
            .remove_item(&r0.id, &victim.device, &victim.stored_as)
            .unwrap();
        assert_eq!(removed.items.len(), 4);
        // the library file is untouched; regeneration must still keep the item out
        assert!(store
            .list(&slug)
            .iter()
            .any(|e| e.stored_as == victim.stored_as));
        assert_eq!(eng.generate_once(&today), 1);
        let r1 = eng.reels_store().get(&r0.id).unwrap();
        assert_eq!(r1.items.len(), 4);
        assert!(r1.items.iter().all(|it| it.stored_as != victim.stored_as));
    }

    #[test]
    fn duplicate_sighting_across_accounts_not_included_twice() {
        let (_td, store, eng, slug) = engine();
        record_photos(&store, &slug, 4);
        let other = store.register("Tablet", "secret2").unwrap();
        let tmp = store.temp_path();
        let bytes = b"photo-bytes-0";
        std::fs::write(&tmp, bytes).unwrap();
        let dup = store
            .record(
                &other.slug,
                &tmp,
                sha256_hex(bytes),
                "dup.jpg",
                "camera",
                "upload",
                bytes.len() as i64,
                "image/jpeg",
            )
            .unwrap();
        assert!(dup.duplicate);
        let raw = std::fs::read_to_string(store.index_path(&other.slug)).unwrap();
        assert!(raw.contains("\"duplicate_of\""), "{raw}");
        let today = local_today();
        assert_eq!(eng.generate_once(&today), 1);
        let reels = eng.reels_store().list(None);
        assert_eq!(reels.len(), 1);
        assert_eq!(reels[0].items.len(), 4);
        assert!(reels[0].items.iter().all(|it| it.device == slug));
        let mut stored: Vec<_> = reels[0].items.iter().map(|i| i.stored_as.clone()).collect();
        stored.sort();
        stored.dedup();
        assert_eq!(stored.len(), 4);
    }

    #[test]
    fn non_media_duplicates_and_binned_files_are_excluded() {
        let (_td, store, eng, slug) = engine();
        record_photos(&store, &slug, 5);
        record_bytes(&store, &slug, "note.txt", "text/plain", b"not a photo");
        // same bytes again in the same account: a sighting, not a second live entry
        let tmp = store.temp_path();
        std::fs::write(&tmp, b"photo-bytes-0").unwrap();
        let dup = store
            .record(
                &slug,
                &tmp,
                sha256_hex(b"photo-bytes-0"),
                "copy.jpg",
                "camera",
                "upload",
                14,
                "image/jpeg",
            )
            .unwrap();
        assert!(dup.duplicate);
        let today = local_today();
        assert_eq!(eng.generate_once(&today), 1);
        assert_eq!(eng.reels_store().list(None)[0].items.len(), 5);
        // delete one photo to the bin -> regeneration drops it
        let first = store
            .list(&slug)
            .into_iter()
            .find(|e| e.name == "p0.jpg")
            .unwrap();
        assert!(store.delete_file(&slug, &first.stored_as).is_some());
        assert_eq!(eng.generate_once(&today), 1);
        let r = eng.reels_store().get(&format!("{today}-day")).unwrap();
        assert_eq!(r.items.len(), 4);
        assert!(r.items.iter().all(|it| it.stored_as != first.stored_as));
    }

    #[test]
    fn used_items_respected_unless_day_has_fewer_than_4_fresh() {
        // 6 items, 2 used on an earlier day -> 4 fresh >= 4: only fresh are used
        let (_td, store, eng, slug) = engine();
        let hashes = record_photos(&store, &slug, 6);
        let today = local_today();
        let earlier = day_before(&today);
        eng.reels_store().mark_used(&hashes[..2], &earlier);
        assert_eq!(eng.generate_once(&today), 1);
        let r = eng.reels_store().list(None).remove(0);
        assert_eq!(r.items.len(), 4);
        let entries = store.list(&slug);
        let used_stored: Vec<String> = entries
            .iter()
            .filter(|e| hashes[..2].contains(&e.hash))
            .map(|e| e.stored_as.clone())
            .collect();
        assert_eq!(used_stored.len(), 2);
        assert!(r
            .items
            .iter()
            .all(|it| !used_stored.contains(&it.stored_as)));

        // 5 items, 2 used on an earlier day -> 3 fresh < 4: all 5 items are used
        let (_td2, store2, eng2, slug2) = engine();
        let hashes2 = record_photos(&store2, &slug2, 5);
        eng2.reels_store().mark_used(&hashes2[..2], &earlier);
        assert_eq!(eng2.generate_once(&today), 1);
        assert_eq!(eng2.reels_store().list(None)[0].items.len(), 5);

        // Items already used *today* stay fresh when today is regenerated:
        // 4 items, all marked used today -> no flip, the same reel is kept.
        let (_td3, store3, eng3, slug3) = engine();
        let hashes3 = record_photos(&store3, &slug3, 4);
        eng3.reels_store().mark_used(&hashes3, &today);
        assert_eq!(eng3.generate_once(&today), 1);
        assert_eq!(eng3.reels_store().list(None)[0].items.len(), 4);
    }

    fn day_before(day: &str) -> String {
        (NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap() - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string()
    }

    #[test]
    fn same_day_regeneration_is_stable_and_keeps_mp4() {
        // 20 items on one day: three runs must publish the same reel, untouched.
        let (_td, store, eng, slug) = engine();
        record_photos(&store, &slug, 20);
        let today = local_today();
        assert_eq!(eng.generate_once(&today), 1);
        let first = eng.reels_store().list(None).remove(0);
        assert_eq!(first.items.len(), 12);
        let id = first.id.clone();
        let items_of = |r: &Reel| -> Vec<(String, String)> {
            r.items
                .iter()
                .map(|it| (it.device.clone(), it.stored_as.clone()))
                .collect()
        };
        for _ in 0..2 {
            assert_eq!(eng.generate_once(&today), 1);
            let again = eng.reels_store().get(&id).unwrap();
            assert_eq!(items_of(&first), items_of(&again));
            assert_eq!(first.created_at, again.created_at);
            assert_eq!(eng.reels_store().list(None).len(), 1);
        }

        // Export state survives an unchanged regeneration...
        eng.reels_store()
            .set_status(&id, "ready", Some("reel.mp4".into()));
        let out_dir = eng.reels_dir().join(&id);
        std::fs::create_dir_all(&out_dir).unwrap();
        std::fs::write(out_dir.join("reel.mp4"), b"mp4").unwrap();
        assert_eq!(eng.generate_once(&today), 1);
        let kept = eng.reels_store().get(&id).unwrap();
        assert_eq!(kept.mp4.as_deref(), Some("reel.mp4"));
        assert!(out_dir.join("reel.mp4").exists());
        // ...but changing the day's items re-publishes it without the stale mp4.
        record_bytes(
            &store,
            &slug,
            "extra.jpg",
            "image/jpeg",
            b"extra-unique-photo",
        );
        assert_eq!(eng.generate_once(&today), 1);
        let changed = eng.reels_store().get(&id).unwrap();
        assert!(changed.mp4.is_none());
        assert!(!out_dir.join("reel.mp4").exists());
    }

    #[test]
    fn earlier_day_used_items_are_not_fresh_today() {
        // A used item from an earlier day is excluded from fresh when >= 4 fresh exist.
        let (_td, store, eng, slug) = engine();
        let today = local_today();
        let hashes = record_photos(&store, &slug, 5);
        eng.reels_store()
            .mark_used(&hashes[..1], &day_before(&today));
        assert_eq!(eng.generate_once(&today), 1);
        let r = eng.reels_store().list(None).remove(0);
        assert_eq!(r.items.len(), 4);
        let used_stored = store
            .list(&slug)
            .into_iter()
            .find(|e| e.hash == hashes[0])
            .unwrap()
            .stored_as;
        assert!(r.items.iter().all(|it| it.stored_as != used_stored));

        // Fewer than 4 fresh (3 fresh, 1 used earlier): fall back to all 4 kept items.
        let (_td2, store2, eng2, slug2) = engine();
        let hashes2 = record_photos(&store2, &slug2, 4);
        eng2.reels_store()
            .mark_used(&hashes2[..1], &day_before(&today));
        assert_eq!(eng2.generate_once(&today), 1);
        assert_eq!(eng2.reels_store().list(None).remove(0).items.len(), 4);

        // An item used on the day itself is still fresh when that day is regenerated.
        let (_td3, store3, eng3, slug3) = engine();
        let hashes3 = record_photos(&store3, &slug3, 5);
        eng3.reels_store().mark_used(&hashes3[..1], &today);
        assert_eq!(eng3.generate_once(&today), 1);
        let r3 = eng3.reels_store().list(None).remove(0);
        let today_stored = store3
            .list(&slug3)
            .into_iter()
            .find(|e| e.hash == hashes3[0])
            .unwrap()
            .stored_as;
        assert!(r3.items.iter().any(|it| it.stored_as == today_stored));
    }

    #[test]
    fn status_reports_engine_state() {
        let (_td, store, eng, slug) = engine();
        record_photos(&store, &slug, 5);
        let s0 = eng.status();
        assert_eq!(s0["ok"], true);
        assert_eq!(s0["enabled"], true);
        assert_eq!(s0["reels_today"], 0);
        assert_eq!(s0["worker_alive"], true);
        assert_eq!(s0["per_day"], 3);
        assert_eq!(s0["ffmpeg"], export::ffmpeg_available());
        assert!(s0["last_generated"].is_null());
        let today = local_today();
        assert_eq!(eng.generate_now(&today), 1);
        let s = eng.status();
        assert_eq!(s["reels_today"], 1);
        assert!(s["last_generated"].as_str().is_some());
    }

    #[test]
    fn set_config_persists_and_wakes_worker() {
        let (td, _store, eng, _slug) = engine();
        let mut cfg = eng.config();
        assert_eq!(cfg.per_day, 3);
        cfg.enabled = false;
        cfg.per_day = 2;
        eng.set_config(cfg);
        let got = eng.config();
        assert!(!got.enabled);
        assert_eq!(got.per_day, 2);
        assert_eq!(eng.status()["enabled"], false);
        assert_eq!(eng.reels_dir(), td.path().join("dest").join("reels"));
    }

    /// Build a store with `n` photos whose search index records carry `titles[i]`
    /// (missing = not indexed), then an engine wired to that search index.
    fn engine_with_search(
        titles: &[&str],
        n: usize,
    ) -> (
        tempfile::TempDir,
        Arc<Store>,
        Arc<ReelsEngine>,
        Arc<SearchEngine>,
    ) {
        use crate::search::SearchEngine;
        let td = tempfile::tempdir().unwrap();
        let dest = td.path().join("dest");
        let store = Arc::new(Store::open(dest.clone()).unwrap());
        let login = store.register("Phone", "secret1").unwrap();
        let hashes = record_photos(&store, &login.slug, n);
        std::fs::create_dir_all(dest.join("search")).unwrap();
        let lines: String = hashes
            .iter()
            .zip(titles.iter())
            .filter(|(_, t)| !t.is_empty())
            .map(|(h, title)| {
                let rec = serde_json::json!({
                    "v": 1, "hash": h, "model": "embeddinggemma-2-q4",
                    "title": title, "source": "vision",
                    "status": "indexed", "vectors": false,
                    "chunks": [{"kind": "image", "text": ""}]
                });
                format!("{rec}\n")
            })
            .collect();
        std::fs::write(dest.join("search").join("index.jsonl"), lines).unwrap();
        let search = SearchEngine::new(
            crate::search::SearchConfig {
                dest: dest.clone(),
                models_dir: td.path().join("models"),
                owned_models_dir: false,
            },
            Arc::clone(&store),
        );
        let eng = ReelsEngine::new(
            &dest.join("reels"),
            &dest,
            Arc::clone(&store),
            Some(Arc::clone(&search)),
            None,
        )
        .unwrap();
        (td, store, eng, search)
    }

    #[test]
    fn place_metadata_creates_a_georgia_memory_reel() {
        let td = tempfile::tempdir().unwrap();
        let dest = td.path().join("dest");
        let store = Arc::new(Store::open(dest.clone()).unwrap());
        let login = store.register("Phone", "secret1").unwrap();
        let search = SearchEngine::new(
            crate::search::SearchConfig {
                dest: dest.clone(),
                models_dir: td.path().join("models"),
                owned_models_dir: false,
            },
            Arc::clone(&store),
        );
        let g = crate::search::geo::GeoPlace {
            lat: 41.7141,
            lon: 44.8403,
            city: Some("Tbilisi".into()),
            country: Some("Georgia".into()),
            cc: Some("GE".into()),
            label: "Tbilisi, Georgia".into(),
            key: "georgia".into(),
        };
        let mut ge_hashes = Vec::new();
        for i in 0..5 {
            let h = record_bytes(
                &store,
                &login.slug,
                &format!("trip{i}.jpg"),
                "image/jpeg",
                format!("georgia-photo-{i}").as_bytes(),
            );
            search.set_geo_place(&h, Some(g.clone())).unwrap();
            ge_hashes.push(h);
        }
        // Two photos elsewhere: not enough for a place reel.
        for i in 0..2 {
            let h = record_bytes(
                &store,
                &login.slug,
                &format!("other{i}.jpg"),
                "image/jpeg",
                format!("other-photo-{i}").as_bytes(),
            );
            search.set_geo_place(&h, None).unwrap();
        }
        let eng = ReelsEngine::new(
            &dest.join("reels"),
            &dest,
            Arc::clone(&store),
            Some(Arc::clone(&search)),
            None,
        )
        .unwrap();
        let today = local_today();
        eng.generate_once(&today);
        let reels = eng.reels_store().list(None);
        let place_reel = reels
            .iter()
            .find(|r| r.id == "place-georgia")
            .expect("place reel generated");
        assert_eq!(place_reel.title, "Georgia memories");
        assert_eq!(place_reel.place.as_deref(), Some("georgia"));
        assert_eq!(place_reel.place_label.as_deref(), Some("Georgia"));
        assert_eq!(place_reel.tags, vec!["georgia".to_string()]);
        assert_eq!(place_reel.items.len(), 5);
        assert!(place_reel
            .items
            .iter()
            .all(|it| it.name.starts_with("trip")));
        // The place tags also feed the theme splitter for daily reels.
        assert!(search
            .tags_for_hash(&ge_hashes[0])
            .iter()
            .any(|t| t == "georgia"));
        // A place with fewer than 4 photos gets no reel.
        let h = record_bytes(&store, &login.slug, "paris.jpg", "image/jpeg", b"paris-1");
        search
            .set_geo_place(
                &h,
                Some(crate::search::geo::GeoPlace {
                    lat: 48.85,
                    lon: 2.35,
                    city: Some("Paris".into()),
                    country: Some("France".into()),
                    cc: Some("FR".into()),
                    label: "Paris, France".into(),
                    key: "france".into(),
                }),
            )
            .unwrap();
        eng.generate_once(&today);
        assert!(!eng
            .reels_store()
            .list(None)
            .iter()
            .any(|r| r.id == "place-france"));
    }

    #[test]
    fn person_faces_create_a_named_memory_reel() {
        let td = tempfile::tempdir().unwrap();
        let dest = td.path().join("dest");
        let store = Arc::new(Store::open(dest.clone()).unwrap());
        let login = store.register("Phone", "secret1").unwrap();
        let search = SearchEngine::new(
            crate::search::SearchConfig {
                dest: dest.clone(),
                models_dir: td.path().join("models"),
                owned_models_dir: false,
            },
            Arc::clone(&store),
        );
        let mut anuj_hashes = Vec::new();
        for i in 0..5 {
            let h = record_bytes(
                &store,
                &login.slug,
                &format!("with_anuj_{i}.jpg"),
                "image/jpeg",
                format!("anuj-photo-{i}").as_bytes(),
            );
            search.seed_face_for_test(&h, "Anuj");
            anuj_hashes.push(h);
        }
        // One photo of someone else: not enough for a reel.
        let other = record_bytes(&store, &login.slug, "priya.jpg", "image/jpeg", b"priya-1");
        search.seed_face_for_test(&other, "Priya");
        let eng = ReelsEngine::new(
            &dest.join("reels"),
            &dest,
            Arc::clone(&store),
            Some(Arc::clone(&search)),
            None,
        )
        .unwrap();
        let today = local_today();
        eng.generate_once(&today);
        let reels = eng.reels_store().list(None);
        let person_reel = reels
            .iter()
            .find(|r| r.id == "person-anuj")
            .expect("person reel generated");
        assert_eq!(person_reel.title, "Anuj's memories");
        assert_eq!(person_reel.person.as_deref(), Some("Anuj"));
        assert_eq!(person_reel.items.len(), 5);
        assert!(person_reel
            .items
            .iter()
            .all(|it| it.name.starts_with("with_anuj")));
        assert!(!reels.iter().any(|r| r.id == "person-priya"));
        // people_hashes lists both people, Anuj first (more photos).
        let ph = search.people_hashes();
        assert_eq!(ph[0].0, "Anuj");
        assert_eq!(ph[0].1.len(), 5);
        // Removing the person reel's only face tag drops the person reel on regen.
        search.delete_person("Anuj").unwrap();
        let _ = anuj_hashes;
        eng.generate_once(&today);
        assert!(!eng
            .reels_store()
            .list(None)
            .iter()
            .any(|r| r.id == "person-anuj"));
    }

    #[test]
    fn search_tags_split_themes_and_set_captions() {
        // 4 of 5 photos are indexed with a "Beach" title -> one theme reel; the
        // 5th joins the only theme.
        let (_td, _store, eng, _search) =
            engine_with_search(&["Beach.jpg", "Beach.jpg", "Beach.jpg", "Beach.jpg", ""], 5);
        let today = local_today();
        assert_eq!(eng.generate_once(&today), 1);
        let r = eng.reels_store().list(None).remove(0);
        assert_eq!(r.id, format!("{today}-beach"));
        assert_eq!(r.title, format!("{} · Beach", weekday_name(&today)));
        assert_eq!(r.tags, vec!["beach".to_string()]);
        assert_eq!(r.items.len(), 5);
        // indexed items carry their first tag as caption; the unindexed 5th has none
        let with_caption = r
            .items
            .iter()
            .filter(|it| it.caption.as_deref() == Some("beach"))
            .count();
        assert_eq!(with_caption, 4, "{:?}", r.items);
        assert!(r
            .items
            .iter()
            .all(|it| it.caption.is_none() || it.caption.as_deref() == Some("beach")));
    }

    #[test]
    fn regeneration_replaces_the_days_reel_set() {
        // Two themes, 4 items each: "beach" and "food".
        let (_td, _store, eng, _search) = engine_with_search(
            &[
                "beach.jpg",
                "beach.jpg",
                "beach.jpg",
                "beach.jpg",
                "food.jpg",
                "food.jpg",
                "food.jpg",
                "food.jpg",
            ],
            8,
        );
        let today = local_today();
        assert_eq!(eng.generate_once(&today), 2);
        let ids: Vec<String> = eng
            .reels_store()
            .list(None)
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, vec![format!("{today}-beach"), format!("{today}-food")]);
        // Bin the 4 "food" photos (p4..p7, recorded last): the day now yields only
        // the beach reel, and the old <today>-food reel must not survive.
        let slug = _store.devices_snapshot()[0].slug.clone();
        for e in _store.list(&slug) {
            if matches!(e.name.as_str(), "p4.jpg" | "p5.jpg" | "p6.jpg" | "p7.jpg") {
                assert!(_store.delete_file(&slug, &e.stored_as).is_some());
            }
        }
        assert_eq!(eng.generate_once(&today), 1);
        let ids: Vec<String> = eng
            .reels_store()
            .list(None)
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, vec![format!("{today}-beach")]);
    }

    #[test]
    fn today_local_respects_offset() {
        let utc = Utc::now().format("%Y-%m-%d").to_string();
        assert_eq!(today_local(Some(0)), utc);
        assert_eq!(today_local(None), local_today());
        let plus = FixedOffset::east_opt(14 * 3600).unwrap();
        let expect = Utc::now()
            .with_timezone(&plus)
            .format("%Y-%m-%d")
            .to_string();
        assert_eq!(today_local(Some(14)), expect);
    }

    #[test]
    fn regeneration_preserves_picked_audio() {
        let (_td, store, eng, slug) = engine();
        record_photos(&store, &slug, 5);
        let today = local_today();
        assert_eq!(eng.generate_once(&today), 1);
        let id = format!("{today}-day");
        let audio = ReelAudio {
            source: "online".into(),
            sha: "abc".into(),
            name: "song.mp3".into(),
            title: None,
            artist: None,
            license: None,
            url: None,
            sha_file: "abc_song.mp3".into(),
        };
        eng.reels_store().set_audio(&id, Some(audio));
        assert_eq!(eng.generate_once(&today), 1);
        assert_eq!(
            eng.reels_store().get(&id).unwrap().audio.unwrap().sha,
            "abc"
        );
        // online audio is resolved only when the cached file exists on disk
        let cached = eng.reels_dir().join("audio").join("abc_song.mp3");
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, b"mp3").unwrap();
        let a = eng.reels_store().get(&id).unwrap().audio.unwrap();
        assert_eq!(eng.resolve_audio(&a), Some(cached));
        // path traversal in sha_file never resolves
        let bad = ReelAudio {
            sha_file: "../index.json".into(),
            ..a
        };
        assert!(eng.resolve_audio(&bad).is_none());
    }

    #[test]
    fn export_without_ffmpeg_errors_before_touching_disk() {
        let td = tempfile::tempdir().unwrap();
        let out = td.path().join("reel.mp4");
        if export::ffmpeg_available() {
            // ffmpeg present: only the cheap not-found error is asserted (no render spawned)
            let (_td2, _store, eng, _slug) = engine();
            assert_eq!(eng.start_export("nope").unwrap_err(), "not found");
            return;
        }
        let err = export::export_mp4(&sample_reel(), &[], None, &out).unwrap_err();
        assert!(err.contains("ffmpeg not installed"), "{err}");
        assert!(!out.exists());
        assert!(!td.path().join("reel.mp4.tmp").exists());

        let (_td2, _store, eng, _slug) = engine();
        assert_eq!(eng.start_export("nope").unwrap_err(), "not found");
        eng.reels_store().upsert(sample_reel());
        assert_eq!(
            eng.start_export("2026-12-31-day").unwrap_err(),
            "ffmpeg not installed"
        );
        assert_eq!(
            eng.reels_store().get("2026-12-31-day").unwrap().status,
            "ready"
        );
    }
}
