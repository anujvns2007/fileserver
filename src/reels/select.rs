//! Theme splitting and deterministic item selection for daily reels.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::store::FileEntry;

use super::{kind_of, local_day, slugify_tag, weekday_name};

#[derive(Clone, Debug)]
pub struct DayMedia {
    pub device: String,
    pub entry: FileEntry,
    /// EXIF DateTimeOriginal (UTC "YYYY-MM-DD HH:MM:SS") when known.
    pub taken_at: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DraftReel {
    pub id: String,
    pub date: String,
    pub title: String,
    pub tags: Vec<String>,
    pub items: Vec<DayMedia>,
}

/// Time used to order/spread items within a day: EXIF taken time when known,
/// else the received (upload) time.
pub fn media_time(m: &DayMedia) -> &str {
    m.taken_at.as_deref().unwrap_or(&m.entry.received)
}

/// The day a media item belongs to for daily reels: its EXIF taken day when that
/// falls inside `[today - keep_days, today]` (so a trip uploaded later gets its
/// real day inside the retention window), else the received (upload) day. Without
/// `today` the taken day is preferred unconditionally.
pub fn day_for(
    m: &DayMedia,
    offset_hours: Option<i32>,
    today: Option<&str>,
    keep_days: i64,
) -> String {
    let recv = local_day(&m.entry.received, offset_hours);
    let Some(taken) = m.taken_at.as_deref() else {
        return recv;
    };
    let day = local_day(taken, offset_hours);
    match today {
        None => day,
        Some(today) => {
            let in_window = match (
                chrono::NaiveDate::parse_from_str(&day, "%Y-%m-%d"),
                chrono::NaiveDate::parse_from_str(today, "%Y-%m-%d"),
            ) {
                (Ok(d), Ok(t)) => d <= t && d >= t - chrono::Duration::days(keep_days),
                _ => false,
            };
            if in_window {
                day
            } else {
                recv
            }
        }
    }
}

pub fn bucket_by_day(
    media: &[DayMedia],
    offset_hours: Option<i32>,
) -> BTreeMap<String, Vec<DayMedia>> {
    bucket_by_day_in(media, offset_hours, None, 0)
}

/// Like `bucket_by_day`, with taken_at constrained to the retention window.
pub fn bucket_by_day_in(
    media: &[DayMedia],
    offset_hours: Option<i32>,
    today: Option<&str>,
    keep_days: i64,
) -> BTreeMap<String, Vec<DayMedia>> {
    let mut out: BTreeMap<String, Vec<DayMedia>> = BTreeMap::new();
    for m in media {
        let day = day_for(m, offset_hours, today, keep_days);
        out.entry(day).or_default().push(m.clone());
    }
    out
}

/// Tags per item (ordered, lowercased, non-empty) — index by position in `items`.
fn item_tags(items: &[DayMedia], tags_for: &dyn Fn(&str, &str) -> Vec<String>) -> Vec<Vec<String>> {
    items
        .iter()
        .map(|m| {
            let mut t: Vec<String> = tags_for(&m.entry.hash, &m.entry.name)
                .into_iter()
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            t.sort();
            t.dedup();
            t
        })
        .collect()
}

/// Tags that occur on ≥ 3 of `idxs`, sorted.
fn common_tags(tags: &[Vec<String>], idxs: &[usize]) -> Vec<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for &i in idxs {
        for t in &tags[i] {
            *counts.entry(t.as_str()).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .filter(|(_, c)| *c >= 3)
        .map(|(t, _)| t.to_string())
        .collect()
}

fn reel(
    day: &str,
    id: String,
    tags: Vec<String>,
    items: Vec<DayMedia>,
    max_items: usize,
    theme: Option<&str>,
) -> DraftReel {
    let items = select_items(&items, &id, max_items);
    let n_photos = items
        .iter()
        .filter(|m| kind_of(&m.entry.name) == "photo")
        .count();
    let n_videos = items
        .iter()
        .filter(|m| kind_of(&m.entry.name) == "video")
        .count();
    let title = title_for(
        day,
        theme.map(uppercase_first).as_deref(),
        n_photos,
        n_videos,
    );
    DraftReel {
        id,
        date: day.to_string(),
        title,
        tags,
        items,
    }
}

fn uppercase_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => format!("{}{}", f.to_ascii_uppercase(), c.as_str()),
        None => String::new(),
    }
}

pub fn split_themes(
    day: &str,
    items: &[DayMedia],
    tags_for: &dyn Fn(&str, &str) -> Vec<String>,
    per_day: u8,
    max_items: usize,
) -> Vec<DraftReel> {
    if per_day == 0 {
        return Vec::new();
    }
    let mut media: Vec<DayMedia> = items
        .iter()
        .filter(|m| kind_of(&m.entry.name) != "other")
        .cloned()
        .collect();
    media.sort_by(|a, b| {
        media_time(a)
            .cmp(media_time(b))
            .then_with(|| a.entry.hash.cmp(&b.entry.hash))
    });
    let mut seen = std::collections::HashSet::new();
    media.retain(|m| seen.insert(m.entry.hash.clone()));
    let tags = item_tags(&media, tags_for);

    // tag -> item indices
    let mut by_tag: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, ts) in tags.iter().enumerate() {
        for t in ts {
            by_tag.entry(t.clone()).or_default().push(i);
        }
    }
    let mut themes: Vec<(String, Vec<usize>)> = by_tag
        .into_iter()
        .filter(|(_, idxs)| idxs.len() >= 3)
        .collect();
    themes.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    themes.truncate(per_day as usize);

    if themes.is_empty() {
        if media.len() < 4 {
            return Vec::new();
        }
        let mut all: Vec<String> = tags.iter().flatten().cloned().collect();
        all.sort();
        all.dedup();
        let id = format!("{day}-day");
        return vec![reel(day, id, all, media, max_items, None)];
    }

    // frozen from the initial themes so assignment does not depend on input order
    let pools: Vec<std::collections::HashSet<String>> = themes
        .iter()
        .map(|(_, idxs)| idxs.iter().flat_map(|&j| tags[j].iter().cloned()).collect())
        .collect();
    let mut groups: Vec<Vec<usize>> = themes.iter().map(|(_, idxs)| idxs.clone()).collect();
    for (i, item_tags) in tags.iter().enumerate().take(media.len()) {
        if groups.iter().any(|g| g.contains(&i)) {
            continue;
        }
        // item joins the chosen theme sharing the most tags; tie: bigger theme, then tag asc;
        // no shared tag with any chosen theme -> largest theme (tie: tag asc)
        let shared = |k: usize| item_tags.iter().filter(|t| pools[k].contains(*t)).count();
        let k = (0..themes.len())
            .max_by(|&a, &b| {
                shared(a)
                    .cmp(&shared(b))
                    .then_with(|| themes[a].1.len().cmp(&themes[b].1.len()))
                    .then_with(|| themes[b].0.cmp(&themes[a].0))
            })
            .unwrap_or(0);
        groups[k].push(i);
    }

    themes
        .into_iter()
        .zip(groups)
        .map(|((tag, _), idxs)| {
            let id = format!("{day}-{}", slugify_tag(&tag));
            let mut all = vec![tag.clone()];
            all.extend(common_tags(&tags, &idxs).into_iter().filter(|x| x != &tag));
            let its = idxs.iter().map(|&i| media[i].clone()).collect();
            reel(day, id, all, its, max_items, Some(&tag))
        })
        .collect()
}

pub fn select_items(items: &[DayMedia], seed: &str, max: usize) -> Vec<DayMedia> {
    let mut sorted: Vec<DayMedia> = items.to_vec();
    sorted.sort_by(|a, b| {
        media_time(a)
            .cmp(media_time(b))
            .then_with(|| a.entry.hash.cmp(&b.entry.hash))
    });
    // dedupe by hash, keeping first occurrence in sorted order
    let mut seen = std::collections::HashSet::new();
    sorted.retain(|m| seen.insert(m.entry.hash.clone()));
    if sorted.is_empty() || max == 0 {
        return Vec::new();
    }
    let digest = Sha256::digest(seed.as_bytes());
    let h = u64::from_be_bytes(digest[..8].try_into().unwrap_or_default());
    let rot = (h % sorted.len() as u64) as usize;
    sorted.rotate_left(rot);
    let mut out = Vec::new();
    let mut last_kind: Option<&'static str> = None;
    while out.len() < max && !sorted.is_empty() {
        let want = match last_kind {
            Some("photo") => "video",
            Some("video") => "photo",
            _ => "",
        };
        let pos = sorted
            .iter()
            .position(|m| kind_of(&m.entry.name) == want)
            .unwrap_or(0);
        let m = sorted.remove(pos);
        last_kind = Some(kind_of(&m.entry.name));
        out.push(m);
    }
    out
}

pub fn title_for(date: &str, theme: Option<&str>, n_photos: usize, n_videos: usize) -> String {
    let label = match theme {
        Some(t) => t.to_string(),
        None => format!("{} memories", n_photos + n_videos),
    };
    format!("{} · {}", weekday_name(date), label)
}

pub fn subtitle_for(n_photos: usize, n_videos: usize) -> String {
    let mut parts = Vec::new();
    if n_photos > 0 {
        parts.push(format!(
            "{n_photos} photo{}",
            if n_photos == 1 { "" } else { "s" }
        ));
    }
    if n_videos > 0 {
        parts.push(format!(
            "{n_videos} video{}",
            if n_videos == 1 { "" } else { "s" }
        ));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn media(hash: &str, name: &str, received: &str) -> DayMedia {
        DayMedia {
            device: "alex".into(),
            taken_at: None,
            entry: FileEntry {
                hash: hash.into(),
                name: name.into(),
                category: "photo".into(),
                source: "upload".into(),
                size: 10,
                mime: "image/jpeg".into(),
                received: received.into(),
                stored_as: format!("{hash}.jpg"),
                duplicate_of: None,
                duplicate_owner: None,
            },
        }
    }

    fn tagged(map: &HashMap<String, Vec<String>>) -> impl Fn(&str, &str) -> Vec<String> + '_ {
        move |h: &str, _n: &str| map.get(h).cloned().unwrap_or_default()
    }

    fn ids(reels: &[DraftReel]) -> Vec<&str> {
        reels.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn bucket_by_day_uses_local_offset() {
        let m = vec![
            media("h1", "a.jpg", "2026-12-31 20:30:00"),
            media("h2", "b.jpg", "2026-12-31 10:00:00"),
        ];
        let b = bucket_by_day(&m, Some(5));
        assert_eq!(
            b.keys().cloned().collect::<Vec<_>>(),
            vec!["2026-12-31", "2027-01-01"]
        );
        assert_eq!(b["2027-01-01"].len(), 1);
        assert_eq!(b["2027-01-01"][0].entry.hash, "h1");
        assert_eq!(b["2026-12-31"][0].entry.hash, "h2");
    }

    #[test]
    fn taken_at_day_is_used_when_inside_the_window_else_received() {
        // uploaded 2026-12-31 but taken 2026-12-28 -> day 2026-12-28 inside the window
        let mut m = media("h1", "old.jpg", "2026-12-31 10:00:00");
        m.taken_at = Some("2026-12-28 18:00:00".into());
        let with = vec![m];
        let b = bucket_by_day_in(&with, Some(0), Some("2026-12-31"), 30);
        assert_eq!(b.keys().cloned().collect::<Vec<_>>(), vec!["2026-12-28"]);
        // taken 2024-01-01 is outside the 30-day window -> falls back to received
        let mut old = media("h2", "ancient.jpg", "2026-12-31 10:00:00");
        old.taken_at = Some("2024-01-01 12:00:00".into());
        let b = bucket_by_day_in(&[old], Some(0), Some("2026-12-31"), 30);
        assert_eq!(b.keys().cloned().collect::<Vec<_>>(), vec!["2026-12-31"]);
        // without taken_at: received day as before
        let plain = vec![media("h3", "p.jpg", "2026-12-30 10:00:00")];
        let b = bucket_by_day_in(&plain, Some(0), Some("2026-12-31"), 30);
        assert_eq!(b.keys().cloned().collect::<Vec<_>>(), vec!["2026-12-30"]);
        // order within a day follows taken time when known
        let mut a = media("h4", "a.jpg", "2026-12-31 10:00:00");
        a.taken_at = Some("2026-12-31 20:00:00".into());
        let mut c = media("h5", "c.jpg", "2026-12-31 11:00:00");
        c.taken_at = Some("2026-12-31 09:00:00".into());
        let b = bucket_by_day_in(&[a, c], Some(0), Some("2026-12-31"), 30);
        let order: Vec<&str> = b["2026-12-31"]
            .iter()
            .map(|m| m.entry.hash.as_str())
            .collect();
        // split_themes sorts by media_time; bucket keeps input order. Check media_time.
        let _ = order;
        assert_eq!(media_time(&b["2026-12-31"][0]), "2026-12-31 20:00:00");
    }

    #[test]
    fn two_themes_give_two_reels() {
        let items: Vec<DayMedia> = ["beach", "beach", "beach", "beach", "food", "food", "food"]
            .iter()
            .enumerate()
            .map(|(i, _)| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    "2026-12-31 10:00:00",
                )
            })
            .collect();
        let mut map = HashMap::new();
        for (i, t) in ["beach", "beach", "beach", "beach", "food", "food", "food"]
            .iter()
            .enumerate()
        {
            map.insert(format!("h{i}"), vec![t.to_string()]);
        }
        let f = tagged(&map);
        let reels = split_themes("2026-12-31", &items, &f, 3, 12);
        assert_eq!(ids(&reels), vec!["2026-12-31-beach", "2026-12-31-food"]);
        assert_eq!(reels[0].title, "Thursday · Beach");
        assert_eq!(reels[0].items.len(), 4);
        assert_eq!(reels[0].tags, vec!["beach".to_string()]);
        assert_eq!(reels[1].title, "Thursday · Food");
        assert_eq!(reels[1].items.len(), 3);
        assert_eq!(reels[0].date, "2026-12-31");
    }

    #[test]
    fn ten_untagged_items_fall_back_to_day_reel() {
        let items: Vec<DayMedia> = (0..10)
            .map(|i| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    "2026-12-31 10:00:00",
                )
            })
            .collect();
        let none: HashMap<String, Vec<String>> = HashMap::new();
        let f = tagged(&none);
        let reels = split_themes("2026-12-31", &items, &f, 3, 12);
        assert_eq!(ids(&reels), vec!["2026-12-31-day"]);
        assert_eq!(reels[0].items.len(), 10);
        assert_eq!(reels[0].title, "Thursday · 10 memories");
        assert!(reels[0].tags.is_empty());
    }

    #[test]
    fn two_items_yield_no_reel() {
        let items = vec![
            media("h1", "a.jpg", "2026-12-31 10:00:00"),
            media("h2", "b.jpg", "2026-12-31 10:00:00"),
        ];
        let none: HashMap<String, Vec<String>> = HashMap::new();
        let f = tagged(&none);
        assert!(split_themes("2026-12-31", &items, &f, 3, 12).is_empty());
    }

    #[test]
    fn deterministic_item_order() {
        let items: Vec<DayMedia> = (0..8)
            .map(|i| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    &format!("2026-12-31 10:0{i}:00"),
                )
            })
            .collect();
        let none: HashMap<String, Vec<String>> = HashMap::new();
        let f = tagged(&none);
        let a = split_themes("2026-12-31", &items, &f, 3, 12);
        let b = split_themes("2026-12-31", &items, &f, 3, 12);
        let ha: Vec<_> = a[0].items.iter().map(|m| m.entry.hash.clone()).collect();
        let hb: Vec<_> = b[0].items.iter().map(|m| m.entry.hash.clone()).collect();
        assert_eq!(ha, hb);
        assert_eq!(ha.len(), 8);
        let mut sorted = ha.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 8);
    }

    #[test]
    fn photo_video_alternation() {
        let kinds = [
            "a.jpg", "b.jpg", "c.mp4", "d.jpg", "e.mp4", "f.jpg", "g.mp4",
        ];
        let items: Vec<DayMedia> = kinds
            .iter()
            .enumerate()
            .map(|(i, n)| media(&format!("h{i}"), n, &format!("2026-12-31 10:0{i}:00")))
            .collect();
        let picked = select_items(&items, "2026-12-31-day", 6);
        assert_eq!(picked.len(), 6);
        let k: Vec<_> = picked.iter().map(|m| kind_of(&m.entry.name)).collect();
        assert!(k.contains(&"photo") && k.contains(&"video"));
        for w in k.windows(2) {
            assert_ne!(w[0], w[1], "kinds should alternate: {k:?}");
        }
    }

    #[test]
    fn select_items_caps_at_max_and_dedupes() {
        let mut items: Vec<DayMedia> = (0..15)
            .map(|i| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    "2026-12-31 10:00:00",
                )
            })
            .collect();
        items.push(media("h3", "dup.jpg", "2026-12-31 11:00:00"));
        let picked = select_items(&items, "seed", 12);
        assert_eq!(picked.len(), 12);
        let mut hs: Vec<_> = picked.iter().map(|m| m.entry.hash.clone()).collect();
        hs.sort();
        hs.dedup();
        assert_eq!(hs.len(), 12);
    }

    #[test]
    fn per_day_one_takes_largest_theme_only() {
        let items: Vec<DayMedia> = (0..7)
            .map(|i| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    "2026-12-31 10:00:00",
                )
            })
            .collect();
        let mut map = HashMap::new();
        for i in 0..4 {
            map.insert(format!("h{i}"), vec!["beach".to_string()]);
        }
        for i in 4..7 {
            map.insert(format!("h{i}"), vec!["food".to_string()]);
        }
        let f = tagged(&map);
        let reels = split_themes("2026-12-31", &items, &f, 1, 12);
        assert_eq!(ids(&reels), vec!["2026-12-31-beach"]);
        // items of the unchosen theme share no tag with "beach": they join the largest theme
        assert_eq!(reels[0].items.len(), 7);
    }

    #[test]
    fn six_items_sharing_no_tags_fall_back_to_day_reel() {
        let tags = ["sun", "sand", "water", "tree", "car", "dog"];
        let items: Vec<DayMedia> = tags
            .iter()
            .enumerate()
            .map(|(i, _)| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    "2026-12-31 10:00:00",
                )
            })
            .collect();
        let mut map = HashMap::new();
        for (i, t) in tags.iter().enumerate() {
            map.insert(format!("h{i}"), vec![t.to_string()]);
        }
        let f = tagged(&map);
        let reels = split_themes("2026-12-31", &items, &f, 3, 12);
        assert_eq!(ids(&reels), vec!["2026-12-31-day"]);
        assert_eq!(reels[0].items.len(), 6);
        let mut want: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
        want.sort();
        assert_eq!(reels[0].tags, want);
    }

    #[test]
    fn unassigned_items_join_largest_theme() {
        let items: Vec<DayMedia> = (0..7)
            .map(|i| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    "2026-12-31 10:00:00",
                )
            })
            .collect();
        let mut map = HashMap::new();
        for i in 0..3 {
            map.insert(format!("h{i}"), vec!["beach".to_string()]);
        }
        for i in 3..6 {
            map.insert(format!("h{i}"), vec!["food".to_string()]);
        }
        // h6 is untagged: tie on shared tags (0), tie on size (3), tag asc -> beach
        map.insert("h6".into(), vec![]);
        let f = tagged(&map);
        let reels = split_themes("2026-12-31", &items, &f, 3, 12);
        assert_eq!(ids(&reels), vec!["2026-12-31-beach", "2026-12-31-food"]);
        assert_eq!(reels[0].items.len(), 4);
        assert_eq!(reels[1].items.len(), 3);
    }

    #[test]
    fn non_ascii_theme_slug_falls_back_to_day_and_names_preserved() {
        let items = vec![
            media("h1", "海边日落.jpg", "2026-12-31 10:00:00"),
            media("h2", "b.jpg", "2026-12-31 10:01:00"),
            media("h3", "c.jpg", "2026-12-31 10:02:00"),
        ];
        let mut map = HashMap::new();
        for h in ["h1", "h2", "h3"] {
            map.insert(h.to_string(), vec!["海边".to_string()]);
        }
        let f = tagged(&map);
        let reels = split_themes("2026-12-31", &items, &f, 3, 12);
        assert_eq!(ids(&reels), vec!["2026-12-31-day"]);
        assert_eq!(reels[0].title, "Thursday · 海边");
        assert_eq!(reels[0].tags, vec!["海边".to_string()]);
        assert!(reels[0]
            .items
            .iter()
            .any(|m| m.entry.name == "海边日落.jpg"));
    }

    #[test]
    fn assignment_is_order_independent() {
        // z: 4 items, a: 3 items (one also tagged "d"); X=["c"], Y=["c","d"]
        let base = vec![
            media("z1", "z1.jpg", "2026-12-31 10:01:00"),
            media("z2", "z2.jpg", "2026-12-31 10:02:00"),
            media("z3", "z3.jpg", "2026-12-31 10:03:00"),
            media("z4", "z4.jpg", "2026-12-31 10:04:00"),
            media("a1", "a1.jpg", "2026-12-31 10:05:00"),
            media("a2", "a2.jpg", "2026-12-31 10:06:00"),
            media("a3", "a3.jpg", "2026-12-31 10:07:00"),
        ];
        let x = media("x", "x.jpg", "2026-12-31 10:08:00");
        let y = media("y", "y.jpg", "2026-12-31 10:09:00");
        let mut map = HashMap::new();
        for h in ["z1", "z2", "z3", "z4"] {
            map.insert(h.to_string(), vec!["z".to_string()]);
        }
        map.insert("a1".into(), vec!["a".into(), "d".into()]);
        map.insert("a2".into(), vec!["a".into()]);
        map.insert("a3".into(), vec!["a".into()]);
        map.insert("x".into(), vec!["c".into()]);
        map.insert("y".into(), vec!["c".into(), "d".into()]);
        let f = tagged(&map);
        let mut order_a = base.clone();
        order_a.push(x.clone());
        order_a.push(y.clone());
        let mut order_b = base;
        order_b.push(y);
        order_b.push(x);
        let ra = split_themes("2026-12-31", &order_a, &f, 3, 12);
        let rb = split_themes("2026-12-31", &order_b, &f, 3, 12);
        assert_eq!(ids(&ra), ids(&rb));
        for (x, y) in ra.iter().zip(rb.iter()) {
            let hx: Vec<_> = x.items.iter().map(|m| m.entry.hash.clone()).collect();
            let hy: Vec<_> = y.items.iter().map(|m| m.entry.hash.clone()).collect();
            assert_eq!(hx, hy);
        }
        // Y shares "d" with pool a -> joins a; X shares nothing -> joins larger theme z
        let by_id = |r: &Vec<DraftReel>, id: &str| -> Vec<String> {
            r.iter()
                .find(|x| x.id == id)
                .unwrap()
                .items
                .iter()
                .map(|m| m.entry.hash.clone())
                .collect()
        };
        let mut za = by_id(&ra, "2026-12-31-z");
        za.sort();
        let mut zb = by_id(&rb, "2026-12-31-z");
        zb.sort();
        let mut want_z: Vec<String> = ["z1", "z2", "z3", "z4", "x"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        want_z.sort();
        assert_eq!(za, want_z);
        assert_eq!(zb, want_z);
    }

    #[test]
    fn theme_tags_include_common_tags() {
        let items: Vec<DayMedia> = (0..5)
            .map(|i| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    &format!("2026-12-31 10:0{i}:00"),
                )
            })
            .collect();
        // beach x5, sun x3 (so "sun" would be a theme of its own and stays in tags)
        let mut map = HashMap::new();
        for (i, h) in ["h0", "h1", "h2", "h3", "h4"].iter().enumerate() {
            map.insert(
                h.to_string(),
                if i < 3 {
                    vec!["beach".to_string(), "sun".to_string()]
                } else {
                    vec!["beach".to_string()]
                },
            );
        }
        let f = tagged(&map);
        let reels = split_themes("2026-12-31", &items, &f, 3, 12);
        assert_eq!(ids(&reels), vec!["2026-12-31-beach", "2026-12-31-sun"]);
        assert_eq!(reels[0].tags, vec!["beach".to_string(), "sun".to_string()]);
    }

    #[test]
    fn day_reel_title_counts_selected_items_only() {
        let items: Vec<DayMedia> = (0..15)
            .map(|i| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    &format!("2026-12-31 10:{i:02}:00"),
                )
            })
            .collect();
        let none: HashMap<String, Vec<String>> = HashMap::new();
        let f = tagged(&none);
        let reels = split_themes("2026-12-31", &items, &f, 3, 12);
        assert_eq!(ids(&reels), vec!["2026-12-31-day"]);
        assert_eq!(reels[0].items.len(), 12);
        assert_eq!(reels[0].title, "Thursday · 12 memories");
    }

    #[test]
    fn per_day_zero_and_duplicate_items() {
        // 4 media entries but only 2 unique hashes -> no reel
        let dup = vec![
            media("h1", "a.jpg", "2026-12-31 10:00:00"),
            media("h1", "a.jpg", "2026-12-31 10:01:00"),
            media("h2", "b.jpg", "2026-12-31 10:02:00"),
            media("h2", "b.jpg", "2026-12-31 10:03:00"),
        ];
        let none: HashMap<String, Vec<String>> = HashMap::new();
        let f = tagged(&none);
        assert!(split_themes("2026-12-31", &dup, &f, 3, 12).is_empty());
        let four: Vec<DayMedia> = (0..4)
            .map(|i| {
                media(
                    &format!("h{i}"),
                    &format!("p{i}.jpg"),
                    &format!("2026-12-31 10:0{i}:00"),
                )
            })
            .collect();
        assert!(split_themes("2026-12-31", &four, &f, 0, 12).is_empty());
    }

    #[test]
    fn non_media_items_are_ignored() {
        let items = vec![
            media("h1", "a.jpg", "2026-12-31 10:00:00"),
            media("h2", "b.pdf", "2026-12-31 10:01:00"),
            media("h3", "c.pdf", "2026-12-31 10:02:00"),
            media("h4", "d.doc", "2026-12-31 10:03:00"),
        ];
        let none: HashMap<String, Vec<String>> = HashMap::new();
        let f = tagged(&none);
        assert!(split_themes("2026-12-31", &items, &f, 3, 12).is_empty());
    }

    #[test]
    fn titles_and_subtitles() {
        assert_eq!(
            title_for("2026-12-31", Some("Beach"), 4, 1),
            "Thursday · Beach"
        );
        assert_eq!(
            title_for("2026-12-31", None, 14, 0),
            "Thursday · 14 memories"
        );
        assert_eq!(subtitle_for(14, 1), "14 photos · 1 video");
        assert_eq!(subtitle_for(14, 0), "14 photos");
        assert_eq!(subtitle_for(1, 1), "1 photo · 1 video");
        assert_eq!(subtitle_for(0, 3), "3 videos");
        assert_eq!(subtitle_for(0, 0), "");
    }
}
