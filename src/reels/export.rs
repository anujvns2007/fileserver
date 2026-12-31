//! Optional MP4 export via an external `ffmpeg` binary.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::Reel;

const EXPORT_TIMEOUT: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_millis(200);
const PHOTO_SECS: f32 = 3.0;
const VIDEO_SECS: f32 = 8.0;
const W: u32 = 1280;
const H: u32 = 720;
const FPS: u32 = 30;

/// Checked on every call (not cached) so installing ffmpeg later just works.
pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn normalize(idx: usize) -> String {
    format!(
        "[{idx}:v]scale={W}:{H}:force_original_aspect_ratio=decrease,\
         pad={W}:{H}:(ow-iw)/2:(oh-ih)/2:color=#14110f,\
         fps={FPS},setsar=1,format=yuv420p[v{idx}]"
    )
}

/// One ffmpeg call: photos as 3 s stills, videos cut to 8 s, concatenated at
/// 1280x720 (letterboxed) and encoded H.264; optional audio track cut to video.
pub fn export_mp4(
    reel: &Reel,
    media_paths: &[(PathBuf, &str)],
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
    cmd.arg("-y")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error");
    for (path, kind) in media_paths {
        if *kind == "video" {
            cmd.arg("-t")
                .arg(format!("{VIDEO_SECS}"))
                .arg("-i")
                .arg(path);
        } else {
            cmd.arg("-loop")
                .arg("1")
                .arg("-t")
                .arg(format!("{PHOTO_SECS}"))
                .arg("-i")
                .arg(path);
        }
    }
    if let Some(a) = audio {
        cmd.arg("-i").arg(a);
    }

    let mut graph: Vec<String> = (0..media_paths.len()).map(normalize).collect();
    let labels: String = (0..media_paths.len()).map(|i| format!("[v{i}]")).collect();
    graph.push(format!(
        "{labels}concat=n={}:v=1:a=0[vout]",
        media_paths.len()
    ));
    if audio.is_some() {
        // Normalise the audio sample rate/layout so any input can be muxed.
        let ai = media_paths.len();
        graph.push(format!(
            "[{ai}:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[aout]"
        ));
    }
    cmd.arg("-filter_complex").arg(graph.join(";"));
    cmd.arg("-map").arg("[vout]");
    cmd.arg("-c:v")
        .arg("libx264")
        .arg("-pix_fmt")
        .arg("yuv420p");
    if audio.is_some() {
        cmd.arg("-map").arg("[aout]");
        cmd.arg("-c:a").arg("aac");
    }
    cmd.arg("-movflags").arg("+faststart");
    if audio.is_some() {
        cmd.arg("-shortest");
    }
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
