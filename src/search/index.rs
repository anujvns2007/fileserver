//! Append-only index of indexed files (JSONL, one record per hash, last wins).

use super::IndexRecord;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

pub struct SearchIndex {
    path: PathBuf,
    records: HashMap<String, IndexRecord>,
}

impl SearchIndex {
    pub fn open(path: &Path) -> io::Result<SearchIndex> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut records = HashMap::new();
        let mut lines = 0usize;
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                lines += 1;
                if let Ok(rec) = serde_json::from_str::<IndexRecord>(line) {
                    records.insert(rec.hash.clone(), rec);
                }
            }
        }
        let mut idx = SearchIndex {
            path: path.to_path_buf(),
            records,
        };
        // Append-only history (re-embeds, re-indexes) grows without bound; compact on
        // startup once dead lines dominate so replay stays fast and the file bounded.
        if lines > idx.records.len() * 2 + 64 {
            let _ = idx.compact();
        }
        Ok(idx)
    }

    pub fn last_by_hash(&self) -> &HashMap<String, IndexRecord> {
        &self.records
    }

    pub fn append(&mut self, rec: &IndexRecord) -> io::Result<()> {
        use std::io::Write;
        let line = serde_json::to_string(rec).map_err(io::Error::other)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(f, "{line}")?;
        f.sync_all()?;
        self.records.insert(rec.hash.clone(), rec.clone());
        Ok(())
    }

    /// Remove one hash from the index (rewrites the file compacted to the current
    /// records). Returns true when a record existed.
    pub fn remove(&mut self, hash: &str) -> io::Result<bool> {
        let existed = self.records.remove(hash).is_some();
        if existed {
            use std::io::Write;
            let mut out = String::new();
            for rec in self.records.values() {
                if let Ok(line) = serde_json::to_string(rec) {
                    out.push_str(&line);
                    out.push('\n');
                }
            }
            let tmp = self.path.with_extension("jsonl.tmp");
            {
                let mut f = std::fs::File::create(&tmp)?;
                f.write_all(out.as_bytes())?;
                f.sync_all()?;
            }
            std::fs::rename(&tmp, &self.path)?;
            if let Some(d) = self.path.parent() {
                if let Ok(f) = std::fs::File::open(d) {
                    let _ = f.sync_all();
                }
            }
        }
        Ok(existed)
    }

    /// Remove several hashes with a single rewrite of the index file.
    pub fn remove_many(&mut self, hashes: &[String]) -> usize {
        let before = self.records.len();
        for h in hashes {
            self.records.remove(h);
        }
        let removed = before - self.records.len();
        if removed > 0 {
            let _ = self.compact();
        }
        removed
    }

    /// Rewrite the file with one line per live record (atomic tmp + fsync + rename).
    pub fn compact(&mut self) -> io::Result<()> {
        use std::io::Write;
        let mut out = String::new();
        for rec in self.records.values() {
            if let Ok(line) = serde_json::to_string(rec) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(out.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)?;
        if let Some(d) = self.path.parent() {
            if let Ok(f) = std::fs::File::open(d) {
                let _ = f.sync_all();
            }
        }
        Ok(())
    }

    pub fn reset(&mut self) -> io::Result<()> {
        std::fs::write(&self.path, b"")?;
        self.records.clear();
        Ok(())
    }

    pub fn vectors(&self) -> Vec<(&str, &[f32])> {
        let mut out = Vec::new();
        for rec in self.records.values() {
            for c in &rec.chunks {
                if let Some(v) = &c.vec {
                    out.push((rec.hash.as_str(), v.as_slice()));
                }
            }
        }
        out
    }

    /// (indexed, skipped, failed)
    pub fn stats(&self) -> (usize, usize, usize) {
        let mut indexed = 0;
        let mut skipped = 0;
        let mut failed = 0;
        for r in self.records.values() {
            match r.status.as_str() {
                "indexed" => indexed += 1,
                "skipped" => skipped += 1,
                _ => failed += 1,
            }
        }
        (indexed, skipped, failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::Chunk;

    fn rec(hash: &str, status: &str, chunks: Vec<Chunk>) -> IndexRecord {
        IndexRecord {
            v: 1,
            hash: hash.into(),
            model: "embeddinggemma-2-q4".into(),
            title: format!("{hash}.jpg"),
            source: "vision".into(),
            status: status.into(),
            reason: None,
            vectors: chunks.iter().any(|c| c.vec.is_some()),
            chunks,
        }
    }

    #[test]
    fn append_replay_roundtrips_vectors_and_last_wins() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("search/index.jsonl");
        let mut idx = SearchIndex::open(&p).unwrap();
        let v: Vec<f32> = (0..256).map(|i| i as f32 / 256.0).collect();
        idx.append(&rec(
            "h1",
            "indexed",
            vec![
                Chunk {
                    kind: "image".into(),
                    text: "a.jpg".into(),
                    ts: None,
                    vec: Some(v.clone()),
                },
                Chunk {
                    kind: "image".into(),
                    text: "b.jpg".into(),
                    ts: None,
                    vec: Some(vec![0.5; 4]),
                },
            ],
        ))
        .unwrap();
        idx.append(&rec("h2", "skipped", vec![])).unwrap();
        assert_eq!(idx.stats(), (1, 1, 0));
        drop(idx);

        let mut idx = SearchIndex::open(&p).unwrap();
        assert_eq!(idx.last_by_hash().len(), 2);
        let got = idx.last_by_hash()["h1"].chunks[0].vec.clone().unwrap();
        assert_eq!(got, v);
        let vecs = idx.vectors();
        assert_eq!(vecs.len(), 2);
        assert!(vecs.iter().any(|(h, _)| *h == "h1"));

        idx.append(&rec(
            "h2",
            "indexed",
            vec![Chunk {
                kind: "text".into(),
                text: "x".into(),
                ts: None,
                vec: Some(vec![1.0; 4]),
            }],
        ))
        .unwrap();
        assert_eq!(idx.last_by_hash()["h2"].status, "indexed");
        drop(idx);
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(
            raw.lines().last().unwrap().contains("\"vec\":\""),
            "vectors are base64-encoded in the file"
        );
        let lines = std::fs::read_to_string(&p).unwrap().lines().count();
        assert_eq!(lines, 3);
        let idx = SearchIndex::open(&p).unwrap();
        assert_eq!(idx.last_by_hash()["h2"].status, "indexed");
        assert_eq!(idx.stats(), (2, 0, 0));
    }

    #[test]
    fn open_compacts_dead_history_lines() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("index.jsonl");
        let mut idx = SearchIndex::open(&p).unwrap();
        for _ in 0..200 {
            idx.append(&rec("h1", "indexed", vec![])).unwrap();
        }
        idx.append(&rec("h2", "indexed", vec![])).unwrap();
        drop(idx);
        assert!(std::fs::read_to_string(&p).unwrap().lines().count() > 100);
        let reopened = SearchIndex::open(&p).unwrap();
        assert_eq!(reopened.last_by_hash().len(), 2);
        assert_eq!(std::fs::read_to_string(&p).unwrap().lines().count(), 2);
    }

    #[test]
    fn remove_drops_one_hash_and_rewrites_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("index.jsonl");
        let mut idx = SearchIndex::open(&p).unwrap();
        idx.append(&rec("h1", "indexed", vec![])).unwrap();
        idx.append(&rec("h2", "indexed", vec![])).unwrap();
        assert!(idx.remove("h1").unwrap());
        assert!(!idx.last_by_hash().contains_key("h1"));
        assert!(idx.last_by_hash().contains_key("h2"));
        let reopened = SearchIndex::open(&p).unwrap();
        assert_eq!(reopened.last_by_hash().len(), 1);
        assert!(reopened.last_by_hash().contains_key("h2"));
        assert!(!idx.remove("nope").unwrap());
    }

    #[test]
    fn reset_truncates_and_clears() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("index.jsonl");
        let mut idx = SearchIndex::open(&p).unwrap();
        idx.append(&rec("h", "indexed", vec![])).unwrap();
        idx.reset().unwrap();
        assert!(idx.last_by_hash().is_empty());
        let idx = SearchIndex::open(&p).unwrap();
        assert!(idx.last_by_hash().is_empty());
    }
}
