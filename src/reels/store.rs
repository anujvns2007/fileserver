//! Reel index, memory and config persistence.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use chrono::{Local, NaiveDate, NaiveDateTime};
use serde::de::DeserializeOwned;

use super::{MemRemoved, Memory, Reel, ReelAudio, ReelItem, ReelsConfig};

const REMOVED_DAYS: i64 = 90;
const USED_DAYS: i64 = 7;
const KEEP_DAYS: i64 = 30;

pub struct ReelStore {
    dir: PathBuf,
    dest: PathBuf,
    index: Mutex<Vec<Reel>>,
    memory: Mutex<Memory>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn parse_day(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

fn age_days(today: NaiveDate, at: &str) -> Option<i64> {
    parse_day(at).map(|d| (today - d).num_days())
}

fn removed_recent(mem: &Memory, device: &str, stored_as: &str, today: NaiveDate) -> bool {
    mem.removed.iter().any(|r| {
        r.device == device
            && r.stored_as == stored_as
            && age_days(today, &r.at).is_some_and(|d| d < REMOVED_DAYS)
    })
}

fn sort_reels(idx: &mut [Reel]) {
    idx.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.id.cmp(&b.id)));
}

fn write_atomic(path: &Path, body: &str) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)
}

/// A corrupt reels file must not stop the server from starting: rename it aside
/// and continue with empty state.
fn read_json<T: DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    match std::fs::read_to_string(path) {
        Ok(t) => match serde_json::from_str(&t) {
            Ok(v) => Ok(v),
            Err(e) => {
                eprintln!(
                    "reels: {} is corrupt ({e}); moving it aside and starting empty",
                    path.display()
                );
                let mut bad = path.as_os_str().to_owned();
                bad.push(".corrupt");
                let _ = std::fs::rename(path, PathBuf::from(bad));
                Ok(T::default())
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

/// Same ids in the same order (device + stored_as); reel item contents may differ.
pub(crate) fn same_items(a: &[ReelItem], b: &[ReelItem]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.device == y.device && x.stored_as == y.stored_as)
}

fn safe_id(id: &str) -> bool {
    !id.is_empty() && !id.contains(['/', '\\']) && !id.contains("..")
}

impl ReelStore {
    pub fn open(reels_dir: &Path, dest: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(reels_dir)?;
        let index: Vec<Reel> = read_json(&reels_dir.join("index.json"))?;
        let memory: Memory = read_json(&reels_dir.join("memory.json"))?;
        let store = Self {
            dir: reels_dir.to_path_buf(),
            dest: dest.to_path_buf(),
            index: Mutex::new(index),
            memory: Mutex::new(memory),
        };
        store.filter_removed();
        Ok(store)
    }

    fn filter_removed(&self) {
        let today = Local::now().date_naive();
        let mut idx = lock(&self.index);
        let mem = lock(&self.memory);
        for reel in idx.iter_mut() {
            reel.items
                .retain(|it| !removed_recent(&mem, &it.device, &it.stored_as, today));
        }
    }

    fn save_index(&self, idx: &[Reel]) {
        let body = serde_json::to_string_pretty(idx).unwrap_or_default();
        let _ = write_atomic(&self.dir.join("index.json"), &body);
    }

    fn save_memory(&self, mem: &Memory) {
        let body = serde_json::to_string_pretty(mem).unwrap_or_default();
        let _ = write_atomic(&self.dir.join("memory.json"), &body);
    }

    pub fn list(&self, device: Option<&str>) -> Vec<Reel> {
        let idx = lock(&self.index);
        let mut out: Vec<Reel> = idx
            .iter()
            .filter(|r| match device {
                None => true,
                Some(dev) => r.items.iter().any(|it| it.device == dev),
            })
            .cloned()
            .collect();
        sort_reels(&mut out);
        out
    }

    pub fn get(&self, id: &str) -> Option<Reel> {
        lock(&self.index).iter().find(|r| r.id == id).cloned()
    }

    /// Best-effort removal of a reel's rendered output (`<reels_dir>/<id>/`).
    fn remove_reel_dir(&self, id: &str) {
        if safe_id(id) {
            let _ = std::fs::remove_dir_all(self.dir.join(id));
        }
    }

    pub fn upsert(&self, mut reel: Reel) {
        let today = Local::now().date_naive();
        let mut idx = lock(&self.index);
        let mem = lock(&self.memory);
        reel.items
            .retain(|it| !removed_recent(&mem, &it.device, &it.stored_as, today));
        match idx.iter_mut().find(|r| r.id == reel.id) {
            Some(existing) => {
                if same_items(&existing.items, &reel.items) {
                    // Unchanged item set: keep the published reel's render state.
                    existing.title = reel.title;
                    existing.subtitle = reel.subtitle;
                    existing.tags = reel.tags;
                    if reel.audio.is_some() {
                        existing.audio = reel.audio;
                    }
                } else {
                    if reel.audio.is_none() {
                        reel.audio = existing.audio.take();
                    }
                    // A changed reel must not serve the previous render.
                    let had_mp4 = existing.mp4.is_some();
                    *existing = reel;
                    if had_mp4 {
                        self.remove_reel_dir(&existing.id);
                    }
                }
            }
            None => idx.push(reel),
        }
        sort_reels(&mut idx);
        self.save_index(&idx);
    }

    pub fn remove_item(&self, id: &str, device: &str, stored_as: &str) -> Option<Reel> {
        let mut idx = lock(&self.index);
        let mut mem = lock(&self.memory);
        let reel = idx.iter_mut().find(|r| r.id == id)?;
        reel.items
            .retain(|it| !(it.device == device && it.stored_as == stored_as));
        let at = Local::now().date_naive().format("%Y-%m-%d").to_string();
        if let Some(entry) = mem
            .removed
            .iter_mut()
            .find(|r| r.device == device && r.stored_as == stored_as)
        {
            entry.at = at;
        } else {
            mem.removed.push(MemRemoved {
                device: device.to_string(),
                stored_as: stored_as.to_string(),
                at,
            });
        }
        // A rendered reel.mp4 no longer matches the reel's items: drop it
        // (a "rendering" export is left to finish and republish).
        if reel.mp4.take().is_some() && reel.status == "ready" {
            self.remove_reel_dir(id);
        }
        let out = reel.clone();
        self.save_memory(&mem);
        self.save_index(&idx);
        Some(out)
    }

    pub fn restore_item(
        &self,
        id: &str,
        device: &str,
        stored_as: &str,
        item: Option<ReelItem>,
    ) -> Option<Reel> {
        let mut idx = lock(&self.index);
        let mut mem = lock(&self.memory);
        if !idx.iter().any(|r| r.id == id) {
            return None;
        }
        let before = mem.removed.len();
        mem.removed
            .retain(|r| !(r.device == device && r.stored_as == stored_as));
        if mem.removed.len() != before {
            self.save_memory(&mem);
        }
        let reel = idx.iter_mut().find(|r| r.id == id)?;
        let mut added = false;
        if let Some(it) = item {
            if !reel
                .items
                .iter()
                .any(|x| x.device == device && x.stored_as == stored_as)
            {
                reel.items.push(it);
                added = true;
            }
        }
        if added && reel.mp4.take().is_some() && reel.status == "ready" {
            self.remove_reel_dir(id);
        }
        let out = reel.clone();
        if added {
            self.save_index(&idx);
        }
        Some(out)
    }

    pub fn set_audio(&self, id: &str, audio: Option<ReelAudio>) -> Option<Reel> {
        let mut idx = lock(&self.index);
        let reel = idx.iter_mut().find(|r| r.id == id)?;
        reel.audio = audio;
        let out = reel.clone();
        self.save_index(&idx);
        Some(out)
    }

    pub fn set_status(&self, id: &str, status: &str, mp4: Option<String>) -> Option<Reel> {
        let mut idx = lock(&self.index);
        let reel = idx.iter_mut().find(|r| r.id == id)?;
        reel.status = status.to_string();
        reel.mp4 = mp4;
        let out = reel.clone();
        self.save_index(&idx);
        Some(out)
    }

    /// Drop reels dated `day` whose id is not in `keep_ids`; other days untouched.
    /// Lock order: index, then memory (same as `upsert`).
    /// Drop rolling reels (`place-*`, `person-*`) whose id is not in `keep_ids`.
    pub fn retain_rolling_reels(&self, keep_ids: &[String]) {
        let mut idx = lock(&self.index);
        let _mem = lock(&self.memory);
        let mut dropped: Vec<String> = Vec::new();
        idx.retain(|r| {
            let rolling = r.id.starts_with("place-") || r.id.starts_with("person-");
            let keep = !rolling || keep_ids.iter().any(|k| k == &r.id);
            if !keep {
                dropped.push(r.id.clone());
            }
            keep
        });
        if !dropped.is_empty() {
            self.save_index(&idx);
            for id in dropped {
                self.remove_reel_dir(&id);
            }
        }
    }

    /// Drop place reels (`id` starting with `place-`) whose id is not in `keep_ids`.
    pub fn retain_place_reels(&self, keep_ids: &[String]) {
        let mut idx = lock(&self.index);
        let _mem = lock(&self.memory);
        let mut dropped: Vec<String> = Vec::new();
        idx.retain(|r| {
            let keep = !r.id.starts_with("place-") || keep_ids.iter().any(|k| k == &r.id);
            if !keep {
                dropped.push(r.id.clone());
            }
            keep
        });
        if !dropped.is_empty() {
            self.save_index(&idx);
            for id in dropped {
                self.remove_reel_dir(&id);
            }
        }
    }

    pub fn retain_day(&self, day: &str, keep_ids: &[String]) {
        let mut idx = lock(&self.index);
        let _mem = lock(&self.memory);
        let mut dropped: Vec<String> = Vec::new();
        idx.retain(|r| {
            let keep = r.date != day || keep_ids.iter().any(|k| k == &r.id);
            if !keep {
                dropped.push(r.id.clone());
            }
            keep
        });
        if !dropped.is_empty() {
            self.save_index(&idx);
            for id in dropped {
                self.remove_reel_dir(&id);
            }
        }
    }

    pub fn record_save(&self, hash: &str) {
        let mut mem = lock(&self.memory);
        *mem.saved.entry(hash.to_string()).or_insert(0) += 1;
        self.save_memory(&mem);
    }

    /// Snapshot of saved counts by hash (`memory.saved`).
    pub fn saved_counts(&self) -> std::collections::HashMap<String, u32> {
        lock(&self.memory).saved.clone()
    }

    pub fn is_removed(&self, device: &str, stored_as: &str, now: NaiveDateTime) -> bool {
        let mem = lock(&self.memory);
        removed_recent(&mem, device, stored_as, now.date())
    }

    pub fn mark_used(&self, hashes: &[String], date: &str) {
        let mut mem = lock(&self.memory);
        for h in hashes {
            mem.used.insert(h.clone(), date.to_string());
        }
        self.save_memory(&mem);
    }

    pub fn used_recently(&self, hash: &str, today: &str) -> bool {
        let mem = lock(&self.memory);
        let Some(today) = parse_day(today) else {
            return false;
        };
        mem.used
            .get(hash)
            .and_then(|at| age_days(today, at))
            .is_some_and(|d| d < USED_DAYS)
    }

    /// Like `used_recently`, but an item used on `today` itself counts as fresh:
    /// regenerating the same day must pick the same items, not alternate sets.
    pub fn used_recently_except(&self, hash: &str, today: &str) -> bool {
        let mem = lock(&self.memory);
        let Some(today) = parse_day(today) else {
            return false;
        };
        let today_s = today.format("%Y-%m-%d").to_string();
        mem.used
            .get(hash)
            .is_some_and(|at| *at != today_s && age_days(today, at).is_some_and(|d| d < USED_DAYS))
    }

    pub fn prune(&self, today: &str) {
        let Some(today) = parse_day(today) else {
            return;
        };
        let mut idx = lock(&self.index);
        let mut mem = lock(&self.memory);
        let cutoff = today - chrono::Duration::days(KEEP_DAYS);
        let mut dropped: Vec<String> = Vec::new();
        idx.retain(|r| {
            let keep = parse_day(&r.date).is_none_or(|d| d >= cutoff);
            if !keep {
                dropped.push(r.id.clone());
            }
            keep
        });
        mem.used
            .retain(|_, at| age_days(today, at).is_some_and(|d| d < USED_DAYS));
        mem.removed
            .retain(|r| age_days(today, &r.at).is_some_and(|d| d < REMOVED_DAYS));
        self.save_index(&idx);
        self.save_memory(&mem);
        for id in dropped {
            self.remove_reel_dir(&id);
        }
    }

    pub fn config(&self) -> ReelsConfig {
        std::fs::read_to_string(self.dest.join("config.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("reels").cloned())
            .and_then(|r| serde_json::from_value::<ReelsConfig>(r).ok())
            .unwrap_or_default()
            .normalized()
    }

    pub fn set_config(&self, cfg: ReelsConfig) {
        let path = self.dest.join("config.json");
        let mut v: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .filter(|v: &serde_json::Value| v.is_object())
            .unwrap_or_else(|| serde_json::json!({}));
        if let Ok(reels) = serde_json::to_value(cfg.normalized()) {
            v["reels"] = reels;
        }
        let _ = std::fs::create_dir_all(&self.dest);
        let _ = write_atomic(&path, &serde_json::to_string_pretty(&v).unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Local};
    use std::fs;

    fn item(device: &str, stored_as: &str) -> ReelItem {
        ReelItem {
            device: device.into(),
            stored_as: stored_as.into(),
            name: format!("{stored_as}.jpg"),
            kind: "photo".into(),
            mime: "image/jpeg".into(),
            size: 10,
            start_sec: None,
            duration_sec: None,
            caption: None,
            added_by: "auto".into(),
        }
    }

    fn reel(id: &str, date: &str, items: Vec<ReelItem>) -> Reel {
        Reel {
            id: id.into(),
            date: date.into(),
            title: "T".into(),
            subtitle: "S".into(),
            tags: vec![],
            place: None,
            place_label: None,
            person: None,
            items,
            audio: None,
            created_at: "2026-12-31 00:00:00".into(),
            status: "ready".into(),
            mp4: None,
        }
    }

    fn audio() -> ReelAudio {
        ReelAudio {
            source: "online".into(),
            sha: "abc".into(),
            name: "song.mp3".into(),
            title: Some("Song".into()),
            artist: None,
            license: None,
            url: None,
            sha_file: "abc_song.mp3".into(),
        }
    }

    fn store() -> (tempfile::TempDir, ReelStore) {
        let td = tempfile::tempdir().unwrap();
        let s = ReelStore::open(&td.path().join("reels"), td.path()).unwrap();
        (td, s)
    }

    fn today_str() -> String {
        Local::now().date_naive().format("%Y-%m-%d").to_string()
    }

    fn read_memory(td: &tempfile::TempDir) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(td.path().join("reels/memory.json")).unwrap())
            .unwrap()
    }

    #[test]
    fn list_newest_first_and_device_filter() {
        let (_td, s) = store();
        s.upsert(reel(
            "2026-12-30-day",
            "2026-12-30",
            vec![item("alex", "a1")],
        ));
        s.upsert(reel(
            "2026-12-31-beach",
            "2026-12-31",
            vec![item("alex", "a2"), item("sam", "s1")],
        ));
        let all = s.list(None);
        assert_eq!(
            all.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["2026-12-31-beach", "2026-12-30-day"]
        );
        assert_eq!(s.list(Some("alex")).len(), 2);
        let sam = s.list(Some("sam"));
        assert_eq!(sam.len(), 1);
        assert_eq!(sam[0].id, "2026-12-31-beach");
        assert!(s.list(Some("nobody")).is_empty());
    }

    #[test]
    fn list_ties_sorted_by_id_asc() {
        let (_td, s) = store();
        s.upsert(reel(
            "2026-12-31-sun",
            "2026-12-31",
            vec![item("alex", "a1")],
        ));
        s.upsert(reel(
            "2026-12-31-beach",
            "2026-12-31",
            vec![item("alex", "a2")],
        ));
        let ids: Vec<_> = s.list(None).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["2026-12-31-beach", "2026-12-31-sun"]);
    }

    #[test]
    fn remove_and_restore_item() {
        let (td, s) = store();
        let r = reel(
            "2026-12-31-beach",
            "2026-12-31",
            vec![item("alex", "a1"), item("alex", "a2")],
        );
        s.upsert(r);
        let removed = s.remove_item("2026-12-31-beach", "alex", "a1").unwrap();
        assert_eq!(removed.items.len(), 1);
        assert_eq!(removed.items[0].stored_as, "a2");
        let now = Local::now().naive_local();
        assert!(s.is_removed("alex", "a1", now));
        assert!(!s.is_removed("alex", "a2", now));
        assert!(s.remove_item("nope", "alex", "a1").is_none());
        assert_eq!(read_memory(&td)["removed"][0]["at"], today_str());
        assert_eq!(read_memory(&td)["removed"][0]["device"], "alex");

        let restored = s
            .restore_item("2026-12-31-beach", "alex", "a1", Some(item("alex", "a1")))
            .unwrap();
        assert_eq!(restored.items.len(), 2);
        assert!(restored.items.iter().any(|i| i.stored_as == "a1"));
        assert!(!s.is_removed("alex", "a1", now));
        // restoring an already-present item does not duplicate it
        let again = s
            .restore_item("2026-12-31-beach", "alex", "a1", Some(item("alex", "a1")))
            .unwrap();
        assert_eq!(again.items.len(), 2);
        assert!(s.restore_item("nope", "alex", "a1", None).is_none());

        // without the item payload, memory is cleared but the item is not re-added
        s.remove_item("2026-12-31-beach", "alex", "a1").unwrap();
        let r2 = s
            .restore_item("2026-12-31-beach", "alex", "a1", None)
            .unwrap();
        assert_eq!(r2.items.len(), 1);
        assert!(!s.is_removed("alex", "a1", now));
    }

    #[test]
    fn is_removed_window_is_90_days() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("reels");
        fs::create_dir_all(&dir).unwrap();
        let today = Local::now().date_naive();
        let recent = (today - Duration::days(89)).format("%Y-%m-%d").to_string();
        let old = (today - Duration::days(90)).format("%Y-%m-%d").to_string();
        let mem = serde_json::json!({"removed":[
            {"device":"alex","stored_as":"a1","at":recent},
            {"device":"alex","stored_as":"a2","at":old}
        ]});
        fs::write(dir.join("memory.json"), mem.to_string()).unwrap();
        let idx = vec![reel(
            "2026-12-31-beach",
            "2026-12-31",
            vec![item("alex", "a1"), item("alex", "a2")],
        )];
        fs::write(dir.join("index.json"), serde_json::to_string(&idx).unwrap()).unwrap();
        let s = ReelStore::open(&dir, td.path()).unwrap();
        let r = s.get("2026-12-31-beach").unwrap();
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.items[0].stored_as, "a2");
        let now = today.and_hms_opt(12, 0, 0).unwrap();
        assert!(s.is_removed("alex", "a1", now));
        assert!(!s.is_removed("alex", "a2", now));
        assert!(!s.is_removed("other", "a1", now));
    }

    #[test]
    fn prune_drops_old_reels_and_old_used() {
        let (td, s) = store();
        s.upsert(reel("2026-12-01-x", "2026-12-01", vec![item("alex", "a1")]));
        s.upsert(reel(
            "2027-01-02-edge",
            "2027-01-02",
            vec![item("alex", "a3")],
        ));
        s.upsert(reel("2027-01-20-y", "2027-01-20", vec![item("alex", "a2")]));
        s.mark_used(&["h1".into()], "2027-01-28");
        s.mark_used(&["h3".into()], "2027-01-20");
        s.prune("2027-02-01");
        let ids: Vec<_> = s.list(None).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["2027-01-20-y", "2027-01-02-edge"]);
        assert!(s.used_recently("h1", "2027-02-01"));
        assert!(!s.used_recently("h3", "2027-02-01"));
        assert!(read_memory(&td)["used"].get("h3").is_none());
        assert!(read_memory(&td)["used"].get("h1").is_some());
        drop(s);
        let s = ReelStore::open(&td.path().join("reels"), td.path()).unwrap();
        assert_eq!(s.list(None).len(), 2);
        assert!(!s.used_recently("h3", "2027-02-01"));
    }

    #[test]
    fn record_save_increments() {
        let (td, s) = store();
        s.record_save("hash1");
        s.record_save("hash1");
        s.record_save("hash2");
        drop(s);
        let _s = ReelStore::open(&td.path().join("reels"), td.path()).unwrap();
        let mem = read_memory(&td);
        assert_eq!(mem["saved"]["hash1"], 2);
        assert_eq!(mem["saved"]["hash2"], 1);
    }

    #[test]
    fn saved_counts_returns_snapshot() {
        let (_td, s) = store();
        assert!(s.saved_counts().is_empty());
        s.record_save("h1");
        s.record_save("h1");
        s.record_save("h2");
        let counts = s.saved_counts();
        assert_eq!(counts.get("h1").copied(), Some(2));
        assert_eq!(counts.get("h2").copied(), Some(1));
        assert_eq!(counts.len(), 2);
    }

    #[test]
    fn used_recently_except_ignores_same_day() {
        let (_td, s) = store();
        s.mark_used(&["h1".into(), "h2".into(), "h3".into()], "2026-12-31");
        s.mark_used(&["h4".into()], "2026-12-24");
        // used on the day itself counts as fresh when regenerating that day
        assert!(!s.used_recently_except("h1", "2026-12-31"));
        // used on another day inside the 7-day window is excluded
        s.mark_used(&["h5".into()], "2026-12-30");
        assert!(s.used_recently_except("h5", "2026-12-31"));
        // used a week ago is no longer recent
        assert!(!s.used_recently_except("h4", "2026-12-31"));
        assert!(!s.used_recently_except("unknown", "2026-12-31"));
    }

    #[test]
    fn corrupt_index_and_memory_are_moved_aside() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("reels");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("index.json"), "{not json").unwrap();
        fs::write(dir.join("memory.json"), "also bad").unwrap();
        let s = ReelStore::open(&dir, td.path()).unwrap();
        assert!(s.list(None).is_empty());
        assert!(s.saved_counts().is_empty());
        assert!(dir.join("index.json.corrupt").exists());
        assert!(dir.join("memory.json.corrupt").exists());
        assert!(!dir.join("index.json").exists());
    }

    #[test]
    fn upsert_preserves_status_mp4_created_at_for_same_items() {
        let (td, s) = store();
        let r = reel("2026-12-31-day", "2026-12-31", vec![item("alex", "a1")]);
        s.upsert(r.clone());
        s.set_status("2026-12-31-day", "ready", Some("reel.mp4".into()));
        let dir = td.path().join("reels/2026-12-31-day");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("reel.mp4"), b"mp4").unwrap();
        let mut same = r.clone();
        same.created_at = "2099-01-01 00:00:00".into();
        same.status = "failed".into();
        s.upsert(same);
        let g = s.get("2026-12-31-day").unwrap();
        assert_eq!(g.created_at, "2026-12-31 00:00:00");
        assert_eq!(g.status, "ready");
        assert_eq!(g.mp4.as_deref(), Some("reel.mp4"));
        assert!(dir.join("reel.mp4").exists());
        // A changed item set clears the stale mp4 and its output.
        let mut changed = r;
        changed.items = vec![item("alex", "a2")];
        s.upsert(changed);
        let g = s.get("2026-12-31-day").unwrap();
        assert!(g.mp4.is_none());
        assert_eq!(g.items[0].stored_as, "a2");
        assert!(!dir.join("reel.mp4").exists());
    }

    #[test]
    fn retain_day_and_prune_remove_reel_output_dirs() {
        let (td, s) = store();
        s.upsert(reel("2026-12-31-a", "2026-12-31", vec![item("alex", "a1")]));
        s.upsert(reel("2026-12-31-b", "2026-12-31", vec![item("alex", "a2")]));
        s.upsert(reel(
            "2027-01-20-keep",
            "2027-01-20",
            vec![item("alex", "a3")],
        ));
        s.upsert(reel(
            "2026-12-20-old",
            "2026-12-20",
            vec![item("alex", "a4")],
        ));
        let dirs: Vec<PathBuf> = [
            "2026-12-31-a",
            "2026-12-31-b",
            "2027-01-20-keep",
            "2026-12-20-old",
        ]
        .iter()
        .map(|id| {
            let d = td.path().join("reels").join(id);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("reel.mp4"), b"x").unwrap();
            d
        })
        .collect();
        s.retain_day("2026-12-31", &["2026-12-31-a".to_string()]);
        assert!(!dirs[1].exists());
        assert!(dirs[0].exists());
        s.prune("2027-01-15");
        assert!(
            dirs[3].exists(),
            "2026-12-20 is inside 30 days of 2027-01-15"
        );
        assert!(dirs[2].exists());
        // prune 2027-02-01: cutoff 2027-01-02 -> only 2026-12-20-old is outside
        s.prune("2027-02-01");
        assert!(!dirs[3].exists());
        assert!(dirs[2].exists());
    }

    #[test]
    fn used_recently_window_is_7_days() {
        let (_td, s) = store();
        s.mark_used(&["h1".into()], "2026-12-31");
        s.mark_used(&["h2".into()], "2026-12-24");
        assert!(s.used_recently("h1", "2026-12-31"));
        assert!(s.used_recently("h1", "2027-01-06"));
        assert!(!s.used_recently("h1", "2027-01-07"));
        assert!(!s.used_recently("h2", "2026-12-31"));
        assert!(!s.used_recently("unknown", "2026-12-31"));
    }

    #[test]
    fn config_round_trips_and_preserves_other_keys() {
        let td = tempfile::tempdir().unwrap();
        fs::write(
            td.path().join("config.json"),
            r#"{"quota_bytes": 123, "reels": {"per_day": 3}}"#,
        )
        .unwrap();
        let s = ReelStore::open(&td.path().join("reels"), td.path()).unwrap();
        let mut cfg = s.config();
        cfg.per_day = 2;
        cfg.music_sources = vec!["http://example/x.json".into()];
        s.set_config(cfg);
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(td.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(v["quota_bytes"], 123);
        assert_eq!(v["reels"]["per_day"], 2);
        assert_eq!(v["reels"]["music_sources"][0], "http://example/x.json");
        let got = s.config();
        assert_eq!(got.per_day, 2);
        assert_eq!(got.music_sources, vec!["http://example/x.json".to_string()]);
        // normalization is applied on save
        let mut bad = s.config();
        bad.per_day = 9;
        s.set_config(bad);
        assert_eq!(s.config().per_day, 3);
    }

    #[test]
    fn config_defaults_without_file() {
        let (_td, s) = store();
        let c = s.config();
        assert!(c.enabled);
        assert_eq!(c.per_day, 3);
        assert!(c.allow_online_music);
        assert!(!c.export_mp4_auto);
        assert_eq!(c.tz_offset_hours, None);
    }

    #[test]
    fn removed_items_persist_and_survive_reupsert() {
        let (td, s) = store();
        let r = reel(
            "2026-12-31-beach",
            "2026-12-31",
            vec![item("alex", "a1"), item("alex", "a2")],
        );
        s.upsert(r.clone());
        s.remove_item("2026-12-31-beach", "alex", "a1").unwrap();
        drop(s);
        let s = ReelStore::open(&td.path().join("reels"), td.path()).unwrap();
        let got = s.get("2026-12-31-beach").unwrap();
        assert_eq!(got.items.len(), 1);
        assert_eq!(got.items[0].stored_as, "a2");
        // re-upserting the full reel keeps the removed item out
        s.upsert(r);
        let got = s.get("2026-12-31-beach").unwrap();
        assert_eq!(got.items.len(), 1);
        assert_eq!(got.items[0].stored_as, "a2");
        assert!(s.is_removed("alex", "a1", Local::now().naive_local()));
    }

    #[test]
    fn upsert_keeps_picked_audio_when_incoming_none() {
        let (_td, s) = store();
        let r = reel("2026-12-31-beach", "2026-12-31", vec![item("alex", "a1")]);
        s.upsert(r.clone());
        let a = s.set_audio("2026-12-31-beach", Some(audio())).unwrap();
        assert_eq!(a.audio.as_ref().unwrap().sha, "abc");
        s.upsert(r.clone());
        let g = s.get("2026-12-31-beach").unwrap();
        assert_eq!(g.audio.as_ref().unwrap().sha_file, "abc_song.mp3");
        // an explicit incoming pick replaces the stored one
        let mut r2 = r;
        r2.audio = Some(ReelAudio {
            sha: "def".into(),
            ..audio()
        });
        s.upsert(r2);
        assert_eq!(s.get("2026-12-31-beach").unwrap().audio.unwrap().sha, "def");
        // set_audio(None) clears it
        assert!(s
            .set_audio("2026-12-31-beach", None)
            .unwrap()
            .audio
            .is_none());
        assert!(s.set_audio("nope", None).is_none());
    }

    #[test]
    fn set_status_updates_and_persists() {
        let (td, s) = store();
        s.upsert(reel(
            "2026-12-31-beach",
            "2026-12-31",
            vec![item("alex", "a1")],
        ));
        let r = s.set_status("2026-12-31-beach", "rendering", None).unwrap();
        assert_eq!(r.status, "rendering");
        assert!(s.set_status("nope", "ready", None).is_none());
        drop(s);
        let s = ReelStore::open(&td.path().join("reels"), td.path()).unwrap();
        assert_eq!(s.get("2026-12-31-beach").unwrap().status, "rendering");
        s.set_status("2026-12-31-beach", "ready", Some("reel.mp4".into()));
        let g = s.get("2026-12-31-beach").unwrap();
        assert_eq!(g.status, "ready");
        assert_eq!(g.mp4.as_deref(), Some("reel.mp4"));
    }

    #[test]
    fn remove_item_clears_rendered_mp4() {
        let (td, s) = store();
        let r = reel(
            "2026-12-31-beach",
            "2026-12-31",
            vec![item("alex", "a1"), item("alex", "a2")],
        );
        s.upsert(r);
        let dir = td.path().join("reels").join("2026-12-31-beach");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("reel.mp4"), b"x").unwrap();
        s.set_status("2026-12-31-beach", "ready", Some("reel.mp4".into()));
        let removed = s.remove_item("2026-12-31-beach", "alex", "a1").unwrap();
        assert!(removed.mp4.is_none());
        assert!(!dir.exists());
        // rendering reels keep their work dir until they finish
        s.set_status("2026-12-31-beach", "rendering", None);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("reel.mp4.tmp"), b"x").unwrap();
        s.remove_item("2026-12-31-beach", "alex", "a2").unwrap();
        assert!(dir.exists());
    }

    #[test]
    fn retain_day_keeps_only_listed_ids_for_that_day() {
        let (td, s) = store();
        s.upsert(reel(
            "2026-12-31-beach",
            "2026-12-31",
            vec![item("alex", "a1")],
        ));
        s.upsert(reel(
            "2026-12-31-food",
            "2026-12-31",
            vec![item("alex", "a2")],
        ));
        s.upsert(reel(
            "2026-12-30-day",
            "2026-12-30",
            vec![item("alex", "a3")],
        ));
        s.retain_day("2026-12-31", &["2026-12-31-beach".to_string()]);
        let ids: Vec<_> = s.list(None).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["2026-12-31-beach", "2026-12-30-day"]);
        // empty keep list removes every reel of that day
        s.retain_day("2026-12-31", &[]);
        let ids: Vec<_> = s.list(None).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["2026-12-30-day"]);
        drop(s);
        let s = ReelStore::open(&td.path().join("reels"), td.path()).unwrap();
        let ids: Vec<_> = s.list(None).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["2026-12-30-day"]);
    }
}
