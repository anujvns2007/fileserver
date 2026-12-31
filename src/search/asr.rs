//! TinyASR wrapper: whole-recording transcription into timestamped segments.

use super::extract::RawChunk;
use super::models::{model_state, ModelState};
use super::Fail;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub text: String,
    pub ts: [f32; 2],
}

pub struct Asr {
    models: tinyasr::Models,
}

/// True when the ASR model files are present and valid.
pub fn available(dir: &Path) -> bool {
    model_state(dir, "asr") == ModelState::Ready
}

impl Asr {
    /// Load from the ASR model folder (`<models-dir>/tinyasr`).
    pub fn load(dir: &Path) -> Result<Self, Fail> {
        let asr =
            std::fs::read(dir.join("en-es-it-pt.tzf")).map_err(|_| Fail::MissingModel("asr"))?;
        let vad =
            std::fs::read(dir.join("silero_vad.onnx")).map_err(|_| Fail::MissingModel("asr"))?;
        let mut models = tinyasr::Models::load(tinyasr::Files {
            asr: &asr,
            vad: &vad,
        })
        .map_err(|e| Fail::Decode(format!("tinyasr load: {e}")))?;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1))
            .unwrap_or(1)
            .clamp(1, 4);
        models.set_threads(threads);
        Ok(Asr { models })
    }

    /// Transcribe 16 kHz mono audio. Empty/silent audio yields no segments.
    pub fn transcribe(&self, pcm: &[f32]) -> Result<Vec<Segment>, Fail> {
        let mut segs: Vec<Segment> = Vec::new();
        let langs = self.models.langs();
        let langs: Vec<&str> = if langs.contains(&"en") {
            vec!["en"]
        } else {
            langs.into_iter().take(1).collect()
        };
        if langs.is_empty() {
            return Err(Fail::Decode("asr model has no languages".into()));
        }
        let tr = tinyasr::Transcription::new(&self.models, pcm, &langs, tinyasr::DEFAULT_BEAM);
        for words in tr {
            let text: String = {
                let mut s = String::new();
                for w in &words {
                    if !s.is_empty() && !w.join {
                        s.push(' ');
                    }
                    s.push_str(&w.text);
                }
                s.trim().to_string()
            };
            if text.is_empty() {
                continue;
            }
            let start = words.first().map(|w| w.start).unwrap_or(0.0);
            let end = words.last().map(|w| w.end).unwrap_or(start);
            segs.push(Segment {
                text,
                ts: [start, end],
            });
        }
        Ok(segs)
    }
}

/// Group segments into ~800-char spoken chunks with [start, end] timestamps.
pub fn segment_chunks(segs: &[Segment]) -> Vec<RawChunk> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut ts0: Option<f32> = None;
    let mut ts1: f32 = 0.0;
    for seg in segs {
        if seg.text.trim().is_empty() {
            continue;
        }
        if !cur.is_empty() && cur.len() + seg.text.len() + 1 > 800 {
            out.push(RawChunk {
                kind: "spoken",
                text: std::mem::take(&mut cur),
                ts: Some([ts0.unwrap_or(0.0), ts1]),
            });
            ts0 = None;
        }
        if ts0.is_none() {
            ts0 = Some(seg.ts[0]);
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(seg.text.trim());
        ts1 = seg.ts[1];
    }
    if !cur.is_empty() {
        out.push(RawChunk {
            kind: "spoken",
            text: cur,
            ts: Some([ts0.unwrap_or(0.0), ts1]),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::models::{model_dir, spec};
    use super::*;

    #[test]
    fn segment_chunks_groups_words_with_time_ranges() {
        let segs: Vec<Segment> = (0..200)
            .map(|i| Segment {
                text: format!("word{i:03}"),
                ts: [i as f32, i as f32 + 1.0],
            })
            .collect();
        let chunks = segment_chunks(&segs);
        assert!(chunks.len() >= 2);
        assert!(chunks.iter().all(|c| c.kind == "spoken"));
        assert!(chunks.iter().all(|c| c.text.len() <= 1000));
        assert_eq!(chunks[0].ts.unwrap()[0], 0.0);
        assert!(chunks.iter().all(|c| c.ts.is_some()));
        assert!(chunks.iter().any(|c| c.text.contains("word00")));
    }

    #[test]
    fn empty_transcript_gives_no_chunks() {
        assert!(segment_chunks(&[]).is_empty());
    }

    #[test]
    fn available_is_false_without_files() {
        let d = tempfile::tempdir().unwrap();
        assert!(!available(d.path()));
    }

    #[test]
    #[ignore]
    fn tinyasr_transcribes_fixture() {
        let dir = std::env::var("FILESERVER_TEST_MODELS").expect("FILESERVER_TEST_MODELS");
        assert!(spec("asr").is_some());
        let mdir = model_dir(Path::new(&dir), "asr");
        let asr = Asr::load(&mdir).unwrap();
        let wav = std::env::var("FILESERVER_TEST_WAV").expect("FILESERVER_TEST_WAV");
        let pcm = super::super::audio::parse_wav_16k(&std::fs::read(wav).unwrap()).unwrap();
        let segs = asr.transcribe(&pcm).unwrap();
        assert!(!segs.is_empty());
        assert!(segs.iter().any(|s| !s.text.trim().is_empty()));
    }
}
