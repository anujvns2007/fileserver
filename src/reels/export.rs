//! Optional MP4 export via an external `ffmpeg` binary.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Reel;

const EXPORT_TIMEOUT: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_millis(200);
const PHOTO_SECS: f32 = 3.0;
const VIDEO_SECS: f32 = 8.0;
const W: u32 = 1280;
const H: u32 = 720;
const FPS: u32 = 30;
const PROBE_TTL: Duration = Duration::from_secs(30);

/// Cached for 30 s so `GET /api/reels/status` does not spawn ffmpeg on every call;
/// installing ffmpeg later still works once the cache expires.
pub fn ffmpeg_available() -> bool {
    static PROBE: OnceLock<Mutex<(Instant, bool)>> = OnceLock::new();
    let m = PROBE.get_or_init(|| Mutex::new((Instant::now() - PROBE_TTL, false)));
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    if g.0.elapsed() < PROBE_TTL {
        return g.1;
    }
    let ok = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    *g = (Instant::now(), ok);
    ok
}

fn normalize(idx: usize) -> String {
    format!(
        "[{idx}:v]scale={W}:{H}:force_original_aspect_ratio=decrease,\
         pad={W}:{H}:(ow-iw)/2:(oh-ih)/2:color=#14110f,\
         fps={FPS},setsar=1,format=yuv420p[v{idx}]"
    )
}

/// Video segment length: the probed duration when known (so a 2 s clip is not
/// padded with a frozen frame), capped at the 8 s highlight cap.
pub fn video_segment_secs(duration_sec: Option<f32>) -> f32 {
    match duration_sec {
        Some(d) if d.is_finite() && d > 0.0 => d.min(VIDEO_SECS),
        _ => VIDEO_SECS,
    }
}

/// ffmpeg arguments (without the final tmp output path): photos as 3 s stills,
/// videos cut to `min(duration, 8 s)`, concatenated at 1280x720 (letterboxed)
/// and encoded H.264; optional audio looped so it covers the whole reel, ending
/// at the video length.
fn ffmpeg_args(media_paths: &[(PathBuf, &str, Option<f32>)], audio: Option<&Path>) -> Vec<String> {
    let n_media = media_paths.len();
    let mut args: Vec<String> = Vec::new();
    let push = |args: &mut Vec<String>, s: &str| args.push(s.to_string());
    for s in ["-y", "-hide_banner", "-loglevel", "error"] {
        push(&mut args, s);
    }
    for (path, kind, dur) in media_paths {
        if *kind == "video" {
            push(&mut args, "-t");
            push(&mut args, &format!("{}", video_segment_secs(*dur)));
            push(&mut args, "-i");
            args.push(path.to_string_lossy().to_string());
        } else {
            push(&mut args, "-loop");
            push(&mut args, "1");
            push(&mut args, "-t");
            push(&mut args, &format!("{PHOTO_SECS}"));
            push(&mut args, "-i");
            args.push(path.to_string_lossy().to_string());
        }
    }
    if let Some(a) = audio {
        // Loop the audio: with `-shortest` the output then ends at the finite video.
        push(&mut args, "-stream_loop");
        push(&mut args, "-1");
        push(&mut args, "-i");
        args.push(a.to_string_lossy().to_string());
    }

    let mut graph: Vec<String> = (0..n_media).map(normalize).collect();
    let labels: String = (0..n_media).map(|i| format!("[v{i}]")).collect();
    graph.push(format!("{labels}concat=n={n_media}:v=1:a=0[vout]"));
    if audio.is_some() {
        // Normalise the audio sample rate/layout so any input can be muxed.
        graph.push(format!(
            "[{n_media}:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[aout]"
        ));
    }
    push(&mut args, "-filter_complex");
    push(&mut args, &graph.join(";"));
    push(&mut args, "-map");
    push(&mut args, "[vout]");
    for s in ["-c:v", "libx264", "-pix_fmt", "yuv420p"] {
        push(&mut args, s);
    }
    if audio.is_some() {
        push(&mut args, "-map");
        push(&mut args, "[aout]");
        push(&mut args, "-c:a");
        push(&mut args, "aac");
    }
    push(&mut args, "-movflags");
    push(&mut args, "+faststart");
    if audio.is_some() {
        push(&mut args, "-shortest");
    }
    args
}

/// One ffmpeg call: photos as 3 s stills, videos cut to 8 s, concatenated at
/// 1280x720 (letterboxed) and encoded H.264; optional audio track looped to video.
pub fn export_mp4(
    reel: &Reel,
    media_paths: &[(PathBuf, &str, Option<f32>)],
    audio: Option<&Path>,
    out: &Path,
) -> Result<(), String> {
    if !ffmpeg_available() {
        return Err("ffmpeg not installed".into());
    }
    if media_paths.is_empty() {
        return Err("reel has no media".into());
    }
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    let mut tmp = out.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);

    let mut cmd = Command::new("ffmpeg");
    cmd.args(ffmpeg_args(media_paths, audio));
    cmd.arg(&tmp);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let result = run_with_timeout(cmd, &tmp);
    match result {
        Ok(()) => std::fs::rename(&tmp, out).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("rename failed: {e}")
        }),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("{e} (reel {})", reel.id))
        }
    }
}

fn run_with_timeout(mut cmd: Command, tmp: &Path) -> Result<(), String> {
    let mut child = cmd.spawn().map_err(|e| {
        let _ = std::fs::remove_file(tmp);
        format!("ffmpeg spawn failed: {e}")
    })?;
    // Drain stderr on a thread so a chatty ffmpeg cannot fill the pipe and block.
    let mut stderr_pipe = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr_pipe.take() {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= EXPORT_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return Err("ffmpeg timed out".into());
                }
                std::thread::sleep(POLL);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(format!("ffmpeg wait failed: {e}"));
            }
        }
    };
    let err = reader.join().unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&err);
        Err(format!(
            "ffmpeg failed ({}): {}",
            status.code().unwrap_or(-1),
            msg.trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_args_loop_audio_before_input_and_shortest() {
        let media = vec![
            (PathBuf::from("/t/a.jpg"), "photo", None),
            (PathBuf::from("/t/b.mp4"), "video", None),
        ];
        let args = ffmpeg_args(&media, Some(Path::new("/t/song.mp3")));
        let pos = |needle: &str| args.iter().position(|a| a == needle);
        let audio_i = args.iter().position(|a| a == "/t/song.mp3").unwrap();
        let loop_pos = args
            .iter()
            .position(|a| a == "-stream_loop")
            .expect("-stream_loop missing");
        assert_eq!(args[loop_pos + 1], "-1");
        assert_eq!(args[loop_pos + 2], "-i");
        assert!(loop_pos < audio_i);
        // the audio input is the last -i, after the media inputs
        let last_i = args.iter().rposition(|a| a == "-i").unwrap();
        assert!(last_i < audio_i);
        assert!(pos("-shortest").is_some());
        assert!(
            args.contains(&"[2:a]aresample=48000".to_string())
                || args.iter().any(|a| a.contains("[2:a]aresample=48000"))
        );
        // known short duration caps the video at its real length
        let short = vec![(PathBuf::from("/t/b.mp4"), "video", Some(2.5f32))];
        let short_args = ffmpeg_args(&short, None);
        let t = short_args.iter().position(|a| a == "-t").unwrap();
        assert_eq!(short_args[t + 1], "2.5");
        let long = vec![(PathBuf::from("/t/b.mp4"), "video", Some(60.0f32))];
        let long_args = ffmpeg_args(&long, None);
        let t = long_args.iter().position(|a| a == "-t").unwrap();
        assert_eq!(long_args[t + 1], "8");
        // no audio: no loop, no shortest
        let no_audio = ffmpeg_args(&media, None);
        assert!(!no_audio
            .iter()
            .any(|a| a == "-stream_loop" || a == "-shortest"));
        assert!(no_audio
            .iter()
            .any(|a| a.contains("concat=n=2:v=1:a=0[vout]")));
    }
}
