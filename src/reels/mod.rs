//! Daily memory reels: shared types and pure helpers.

pub mod music;
pub mod select;
pub mod store;

use std::collections::HashMap;

use chrono::{FixedOffset, Local, NaiveDate, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Reel {
    pub id: String,
    pub date: String,
    pub title: String,
    pub subtitle: String,
    #[serde(default)]
    pub tags: Vec<String>,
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
}
