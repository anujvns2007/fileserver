//! TinyASR wrapper: whole-recording transcription into timestamped segments.

use super::extract::RawChunk;
use super::models::{model_state, ModelState};
use super::Fail;
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub text: String,
    pub ts: [f32; 2],
}

pub struct Asr {
    models: tinyasr::Models,
}

/// Join recognized words into text, respecting tinyasr's `join` flag (no space before joined tokens).
pub fn join_words(words: &[tinyasr::Word]) -> String {
    let mut s = String::new();
    for w in words {
        if !s.is_empty() && !w.join {
            s.push(' ');
        }
        s.push_str(&w.text);
    }
    s.trim().to_string()
}

/// Accumulated state of a live streaming session.
#[derive(Default, Clone)]
struct LiveText {
    committed: Vec<tinyasr::Word>,
    partial: Vec<tinyasr::Word>,
}

impl LiveText {
    fn apply(&mut self, ev: tinyasr::Event) {
        match ev {
            tinyasr::Event::Commit(ws) => {
                self.committed.extend(ws);
                self.partial.clear();
            }
            tinyasr::Event::Partial { open, tail } => {
                self.partial = open;
                self.partial.extend(tail);
            }
            tinyasr::Event::Replace(ws) => {
                self.committed = ws;
                self.partial.clear();
            }
            tinyasr::Event::Language(_) | tinyasr::Event::Eou { .. } => {}
        }
    }
    /// Committed + partial (live transcript the UI shows).
    fn text(&self) -> String {
        let mut all = self.committed.clone();
        all.extend(self.partial.iter().cloned());
        join_words(&all)
    }
    fn final_text(&self) -> String {
        join_words(&self.committed)
    }
}

/// One live streaming push result.
#[derive(Debug, Clone)]
pub struct StreamUpdate {
    /// Live transcript: committed words + the in-progress partial.
    pub text: String,
    /// Final transcript (committed words only).
    pub final_text: String,
    /// True when `finish` was called and the session ended.
    pub ended: bool,
}

enum StreamCmd {
    Push(Vec<f32>, std::sync::mpsc::SyncSender<StreamUpdate>),
    Finish(std::sync::mpsc::SyncSender<StreamUpdate>),
}

/// Handle to a live TinyASR streaming session running on its own thread.
/// TinyASR's `Session` borrows `&Models`, so the thread owns the `Arc<Asr>` and
/// keeps the session for its lifetime; commands are serialized through a channel.
#[derive(Clone)]
pub struct StreamHandle {
    tx: std::sync::mpsc::Sender<StreamCmd>,
}

impl StreamHandle {
    pub fn push(&self, pcm: &[f32]) -> Result<StreamUpdate, Fail> {
        let (rtx, rrx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(StreamCmd::Push(pcm.to_vec(), rtx))
            .map_err(|_| Fail::Decode("voice stream ended".into()))?;
        rrx.recv_timeout(std::time::Duration::from_secs(30))
            .map_err(|_| Fail::Decode("voice stream timeout".into()))
    }

    pub fn finish(&self) -> Result<StreamUpdate, Fail> {
        let (rtx, rrx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(StreamCmd::Finish(rtx))
            .map_err(|_| Fail::Decode("voice stream ended".into()))?;
        rrx.recv_timeout(std::time::Duration::from_secs(30))
            .map_err(|_| Fail::Decode("voice stream timeout".into()))
    }
}

impl Asr {
    /// Start a live streaming session (own thread, borrows this `Arc<Asr>`).
    pub fn start_stream(self: &Arc<Self>) -> Result<StreamHandle, Fail> {
        let langs = self.models.langs();
        let lang: String = if langs.contains(&"en") {
            "en".to_string()
        } else {
            langs
                .first()
                .map(|s| s.to_string())
                .ok_or_else(|| Fail::Decode("asr model has no languages".into()))?
        };
        let asr = Arc::clone(self);
        let (tx, rx) = std::sync::mpsc::channel::<StreamCmd>();
        std::thread::Builder::new()
            .name("voice-stream".into())
            .spawn(move || {
                let mut sess = tinyasr::Session::new(
                    &asr.models,
                    &[lang.as_str()],
                    tinyasr::Options::default(),
                );
                let mut live = LiveText::default();
                loop {
                    // Idle timeout: drop abandoned sessions (client closed the tab etc.).
                    match rx.recv_timeout(std::time::Duration::from_secs(60)) {
                        Ok(StreamCmd::Push(pcm, reply)) => {
                            for ev in sess.push(&pcm) {
                                live.apply(ev);
                            }
                            let _ = reply.send(StreamUpdate {
                                text: live.text(),
                                final_text: live.final_text(),
                                ended: false,
                            });
                        }
                        Ok(StreamCmd::Finish(reply)) => {
                            for ev in sess.finish() {
                                live.apply(ev);
                            }
                            let _ = reply.send(StreamUpdate {
                                text: live.final_text(),
                                final_text: live.final_text(),
                                ended: true,
                            });
                            break;
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| Fail::Decode(format!("spawn voice stream: {e}")))?;
        Ok(StreamHandle { tx })
    }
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
    fn join_words_respects_join_flag() {
        let w = |t: &str, j: bool| tinyasr::Word {
            text: t.into(),
            start: 0.0,
            end: 0.0,
            join: j,
        };
        assert_eq!(
            join_words(&[w("Hello", false), w("world", false)]),
            "Hello world"
        );
        assert_eq!(join_words(&[w("caf", false), w("é", true)]), "café");
        assert_eq!(join_words(&[]), "");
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
