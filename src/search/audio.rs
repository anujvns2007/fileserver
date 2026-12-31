//! Audio decoding to 16 kHz mono f32 and WAV voice-clip parsing.

use super::Fail;
use std::path::Path;

pub const VOICE_SAMPLE_RATE: u32 = 16_000;

const WINDOW_SAMPLES: usize = 10 * VOICE_SAMPLE_RATE as usize;

/// Decode a media file's first audio track to 16 kHz mono f32, calling
/// `on_window` with consecutive windows (~10 s) and the window's start time (s).
/// Returns total decoded seconds. Linear resampling is adequate for speech.
///
/// shortcut: linear resampling, upgrade to band-limited sinc if speech accuracy needs it.
pub fn decode_to_16k_mono(
    path: &Path,
    max_secs: f32,
    mut on_window: impl FnMut(&[f32], f32) -> Result<(), Fail>,
) -> Result<f32, Fail> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::errors::Error as SymError;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let src = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(src), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| Fail::Decode(format!("probe: {e}")))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| Fail::Decode("no_audio_track".into()))?;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|c| c.audio())
        .ok_or_else(|| Fail::Decode("no audio params".into()))?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
        .map_err(|e| Fail::Decode(format!("codec: {e}")))?;
    let track_id = track.id;

    let mut win: Vec<f32> = Vec::with_capacity(WINDOW_SAMPLES);
    let mut win_start_secs = 0f32;
    let mut total_out: u64 = 0;
    let max_samples = (max_secs * VOICE_SAMPLE_RATE as f32) as u64;

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(_)) => break,
            Err(e) => return Err(Fail::Decode(e.to_string())),
        };
        if packet.track_id != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymError::DecodeError(_)) | Err(SymError::IoError(_)) => continue,
            Err(e) => return Err(Fail::Decode(e.to_string())),
        };
        let spec = decoded.spec();
        let rate = spec.rate().max(1);
        let channels = spec.channels().count().max(1);
        let frames = decoded.frames();
        let mut interleaved: Vec<f32> = Vec::with_capacity(frames * channels);
        decoded.copy_to_vec_interleaved(&mut interleaved);
        // Downmix to mono.
        let mono: Vec<f32> = interleaved
            .chunks_exact(channels)
            .map(|c| c.iter().sum::<f32>() / channels as f32)
            .collect();
        // Linear resample to 16 kHz.
        let step = rate as f64 / VOICE_SAMPLE_RATE as f64;
        let out_len = ((mono.len() as f64) / step).floor() as usize;
        for i in 0..out_len {
            let pos = i as f64 * step;
            let p0 = pos.floor() as usize;
            let frac = (pos - p0 as f64) as f32;
            let a = mono.get(p0).copied().unwrap_or(0.0);
            let b = mono.get(p0 + 1).copied().unwrap_or(a);
            win.push(a + (b - a) * frac);
            total_out += 1;
            if win.len() >= WINDOW_SAMPLES {
                on_window(&win, win_start_secs)?;
                win_start_secs += win.len() as f32 / VOICE_SAMPLE_RATE as f32;
                win.clear();
            }
        }
        if total_out >= max_samples {
            return Err(Fail::TooLarge);
        }
    }
    if !win.is_empty() {
        on_window(&win, win_start_secs)?;
        win_start_secs += win.len() as f32 / VOICE_SAMPLE_RATE as f32;
    }
    Ok(win_start_secs)
}

/// Parse a 16-bit PCM mono 16 kHz WAV (the voice-search upload contract).
pub fn parse_wav_16k(bytes: &[u8]) -> Result<Vec<f32>, Fail> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(Fail::Decode("not a RIFF/WAVE file".into()));
    }
    let mut pos = 12usize;
    let mut fmt_ok = false;
    let mut data: Option<(usize, usize)> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let body = pos + 8;
        if body + len > bytes.len() {
            return Err(Fail::Decode("truncated WAV chunk".into()));
        }
        if id == b"fmt " {
            if len < 16 {
                return Err(Fail::Decode("short fmt chunk".into()));
            }
            let fmt = u16::from_le_bytes([bytes[body], bytes[body + 1]]);
            let channels = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]);
            let rate = u32::from_le_bytes([
                bytes[body + 4],
                bytes[body + 5],
                bytes[body + 6],
                bytes[body + 7],
            ]);
            let bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
            if fmt != 1 || channels != 1 || rate != VOICE_SAMPLE_RATE || bits != 16 {
                return Err(Fail::Decode(format!(
                    "expected PCM16 mono 16 kHz, got fmt={fmt} ch={channels} rate={rate} bits={bits}"
                )));
            }
            fmt_ok = true;
        } else if id == b"data" {
            data = Some((body, len));
        }
        pos = body + len + (len % 2);
    }
    if !fmt_ok {
        return Err(Fail::Decode("missing fmt chunk".into()));
    }
    let (off, len) = data.ok_or_else(|| Fail::Decode("missing data chunk".into()))?;
    if len % 2 != 0 {
        return Err(Fail::Decode("odd data length".into()));
    }
    let mut out = Vec::with_capacity(len / 2);
    for c in bytes[off..off + len].as_chunks::<2>().0 {
        out.push(i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0);
    }
    Ok(out)
}

/// Build a 16-bit mono WAV at 16 kHz (used by tests and fixtures).
pub fn encode_wav_16k(samples: &[f32]) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&VOICE_SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(VOICE_SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(secs: f32, hz: f32) -> Vec<f32> {
        let n = (secs * VOICE_SAMPLE_RATE as f32) as usize;
        (0..n)
            .map(|i| {
                (2.0 * std::f32::consts::PI * hz * i as f32 / VOICE_SAMPLE_RATE as f32).sin() * 0.5
            })
            .collect()
    }

    #[test]
    fn parse_wav_16k_roundtrips_samples() {
        let s = sine(0.5, 440.0);
        let wav = encode_wav_16k(&s);
        let got = parse_wav_16k(&wav).unwrap();
        assert_eq!(got.len(), 8000);
        let peak = got.iter().fold(0f32, |a, b| a.max(b.abs()));
        assert!((peak - 0.5).abs() < 0.01, "peak {peak}");
    }

    #[test]
    fn parse_wav_rejects_non_pcm_and_odd_lengths() {
        let mut wav = encode_wav_16k(&sine(0.1, 440.0));
        wav[20] = 3; // format tag 3 (float) — not 16-bit PCM
        assert!(matches!(parse_wav_16k(&wav), Err(Fail::Decode(_))));
        let mut wav = encode_wav_16k(&sine(0.1, 440.0));
        wav.truncate(wav.len() - 1); // odd/truncated data
        assert!(matches!(parse_wav_16k(&wav), Err(Fail::Decode(_))));
        assert!(matches!(parse_wav_16k(b"nope"), Err(Fail::Decode(_))));
    }

    #[test]
    fn decode_to_16k_mono_decodes_wav_in_windows() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.wav");
        // 12 s sine -> 2 windows (10 s + 2 s)
        std::fs::write(&p, encode_wav_16k(&sine(12.0, 220.0))).unwrap();
        let mut windows = Vec::new();
        let total = decode_to_16k_mono(&p, 4.0 * 3600.0, |w, start| {
            windows.push((w.len(), start));
            assert!(w.iter().all(|x| x.abs() <= 1.0));
            Ok(())
        })
        .unwrap();
        assert!((total - 12.0).abs() < 0.05, "total {total}");
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].0, 160_000);
        assert!((windows[1].1 - 10.0).abs() < 0.05);
    }

    #[test]
    fn decode_rejects_unknown_bytes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.mp3");
        std::fs::write(&p, b"not audio").unwrap();
        let r = decode_to_16k_mono(&p, 3600.0, |_, _| Ok(()));
        assert!(matches!(r, Err(Fail::Decode(_))), "{r:?}");
    }
}
