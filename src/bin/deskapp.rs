//! Photo Sync Desktop — single-click desktop shell (wry + tao, no Electron).
//! Spawns the `fileserver` binary as a child process, exposes IPC commands to the
//! bundled desktop/index.html UI (start/stop server, folder picker, status, delete).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::{http::Request, PermissionKind, PermissionResponse, WebViewBuilder};

struct Ctx {
    child: Mutex<Option<Child>>,
    dest: Mutex<String>,
    cert_dir: Mutex<String>,
    port: Mutex<u16>,
    lan_url: Mutex<String>,
    autostart: Mutex<bool>,
    models_dir: Mutex<String>,
}

/// Default models folder: macOS Application Support / PhotoSync / models.
fn default_models_dir() -> String {
    let base = if cfg!(target_os = "macos") {
        std::env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join("Library").join("Application Support"))
    } else {
        std::env::var("XDG_DATA_HOME")
            .ok()
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".local").join("share"))
            })
    };
    base.map(|b| {
        b.join("PhotoSync")
            .join("models")
            .to_string_lossy()
            .to_string()
    })
    .unwrap_or_default()
}

/// Candidates: next to the executable, ../Resources (macOS .app), or the cwd/workspace.
fn bundled_candidates(rel: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join(rel));
            out.push(dir.join("..").join("Resources").join(rel));
            out.push(dir.join("..").join("share").join("photosync").join(rel));
            if let Some(ws) = dir.ancestors().find(|p| p.join("Cargo.toml").exists()) {
                out.push(ws.join(rel));
            }
        }
    }
    out.push(PathBuf::from(rel));
    out
}

fn read_bundled(rel: &str) -> Option<String> {
    bundled_candidates(rel)
        .into_iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
}

fn resolve_bundled(rel: &str) -> Option<PathBuf> {
    bundled_candidates(rel).into_iter().find(|p| p.exists())
}

fn log_path() -> PathBuf {
    let base: Option<PathBuf> = if cfg!(target_os = "macos") {
        std::env::var("HOME").ok().map(|h| {
            PathBuf::from(h)
                .join("Library")
                .join("Logs")
                .join("PhotoSync")
        })
    } else {
        std::env::var("XDG_STATE_HOME")
            .ok()
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".local").join("state"))
            })
            .map(|b| b.join("PhotoSync"))
    };
    base.unwrap_or_else(std::env::temp_dir)
        .join("fileserver.log")
}

fn config_path() -> Option<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        std::env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join("Library").join("Application Support"))
    } else {
        std::env::var("XDG_CONFIG_HOME")
            .ok()
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".config"))
            })
    }?;
    Some(base.join("PhotoSync").join("config.json"))
}

fn load_config() -> serde_json::Value {
    config_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_config(v: &serde_json::Value) {
    if let Some(p) = config_path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// Keep the server log bounded: rotate to `.1` when it grows past 10 MB.
fn rotate_log_if_big(path: &Path) {
    if let Ok(m) = std::fs::metadata(path) {
        if m.len() > 10 * 1024 * 1024 {
            let old = path.with_extension("log.1");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(path, &old);
        }
    }
}

fn free_bytes(dest: &str) -> Option<u64> {
    let dir = if dest.is_empty() { "." } else { dest };
    let dir = if Path::new(dir).exists() {
        dir.to_string()
    } else {
        std::env::var("HOME").unwrap_or_else(|_| ".".into())
    };
    let out = Command::new("df").args(["-k", &dir]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().nth(1)?;
    let avail: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    Some(avail * 1024)
}

fn cert_not_after(cert_dir: &str) -> Option<String> {
    let pem = Path::new(cert_dir).join("server.pem");
    if !pem.exists() {
        return None;
    }
    let out = Command::new("openssl")
        .args(["x509", "-enddate", "-noout", "-in"])
        .arg(&pem)
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let v = s.trim().strip_prefix("notAfter=")?;
    Some(v.to_string())
}

fn server_binary() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    // Bundled app: fileserver sits next to the executable (Contents/MacOS/fileserver).
    if let Some(dir) = exe.parent() {
        let direct = dir.join("fileserver");
        if direct.exists() {
            return direct;
        }
        #[cfg(target_os = "macos")]
        {
            // Running from target/release/deskapp -> sibling fileserver in target/release.
            if let Some(parent) = dir.parent() {
                let _ = parent;
            }
        }
        if let Some(ws) = dir.ancestors().find(|p| p.join("Cargo.toml").exists()) {
            for cand in ["target/release/fileserver", "target/debug/fileserver"] {
                let p = ws.join(cand);
                if p.exists() {
                    return p;
                }
            }
        }
    }
    PathBuf::from("fileserver")
}

fn default_dest() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let p = PathBuf::from(home).join("PhotoSync");
    let _ = std::fs::create_dir_all(&p);
    p
}

fn lan_ip() -> String {
    for iface in ["en0", "en1"] {
        if let Ok(out) = Command::new("ipconfig").args(["getifaddr", iface]).output() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() && !s.starts_with("127.") {
                return s;
            }
        }
    }
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".into()
}

fn local_base(port: u16) -> String {
    format!("https://127.0.0.1:{}", port)
}

fn wait_health(port: u16, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        let out = Command::new("curl")
            .args([
                "-sk",
                "-m",
                "2",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                &format!("{}/api/health", local_base(port)),
            ])
            .output();
        if let Ok(o) = out {
            if String::from_utf8_lossy(&o.stdout).trim() == "200" {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

fn cmd_pick_folder() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("Choose storage folder")
        .pick_folder()
        .map(|p| p.to_string_lossy().to_string())
}

fn cmd_open_url(url: &str) {
    let _ = Command::new("open").arg(url).spawn();
}

fn cmd_copy(text: &str) {
    use std::io::Write;
    if let Ok(mut p) = Command::new("pbcopy").stdin(Stdio::piped()).spawn() {
        let _ = p.stdin.as_mut().map(|s| s.write_all(text.as_bytes()));
        let _ = p.wait();
    }
}

fn cmd_start(ctx: &Ctx, port: u16, dest: &str, cert_dir: &str) -> Result<(), String> {
    // An orphan from a previously killed app instance holds the port; stop it first.
    // (The current in-process child, if any, is tracked in ctx.child, not the pid file.)
    if ctx.child.lock().unwrap().is_none() {
        kill_stale_server();
    }
    stop_locked(ctx);
    let dest = if dest.is_empty() {
        default_dest().to_string_lossy().to_string()
    } else {
        dest.to_string()
    };
    let _ = std::fs::create_dir_all(&dest);
    let bin = server_binary();
    let cert_dir = if cert_dir.is_empty() {
        "certs".to_string()
    } else {
        cert_dir.to_string()
    };
    let cert_path = std::fs::canonicalize(&cert_dir).unwrap_or_else(|_| PathBuf::from(&cert_dir));
    let mut cmd = Command::new(&bin);
    cmd.args([
        "--port",
        &port.to_string(),
        "--dest",
        &dest,
        "--local-http",
        "44790",
    ]);
    // Only pass --cert-dir when the cert files actually exist; otherwise the
    // server generates a self-signed cert under <dest>/certs.
    if cert_path.join("server.pem").exists() {
        cmd.args(["--cert-dir", &cert_path.to_string_lossy()]);
    }
    let mdir = ctx.models_dir.lock().unwrap().clone();
    if !mdir.is_empty() {
        let _ = std::fs::create_dir_all(&mdir);
        cmd.args(["--models-dir", &mdir]);
    }
    if let Some(assets) = resolve_bundled("assets") {
        cmd.args(["--index", &assets.join("index.html").to_string_lossy()]);
    }
    if !cert_path.join("server.pem").exists() {
        cmd.arg("--http");
    }
    let lp = log_path();
    if let Some(dir) = lp.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    rotate_log_if_big(&lp);
    let logf = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&lp)
        .ok();
    cmd.env("RUST_LOG", "info");
    cmd.stdin(Stdio::null());
    match logf {
        Some(f) => {
            let f2 = f.try_clone().ok();
            cmd.stdout(Stdio::from(f));
            if let Some(f2) = f2 {
                cmd.stderr(Stdio::from(f2));
            } else {
                cmd.stderr(Stdio::null());
            }
        }
        None => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    // A just-stopped old server may still hold the local-http port for a moment;
    // wait up to ~3 s for it before spawning so the child does not panic on bind.
    for _ in 0..30 {
        if local_http_free() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("spawn {}: {}", bin.display(), e))?;
    if let Some(dir) = pid_path().parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(pid_path(), child.id().to_string());
    *ctx.child.lock().unwrap() = Some(child);
    *ctx.dest.lock().unwrap() = dest;
    *ctx.cert_dir.lock().unwrap() = cert_dir;
    *ctx.port.lock().unwrap() = port;
    if !wait_health(port, Duration::from_secs(12)) {
        stop_locked(ctx);
        return Err("server did not become healthy".into());
    }
    let ip = lan_ip();
    let dashed = ip.replace('.', "-");
    let url = format!(
        "https://{}.my.local-ip.co{}",
        dashed,
        if port == 443 {
            String::new()
        } else {
            format!(":{}", port)
        }
    );
    *ctx.lan_url.lock().unwrap() = url;
    Ok(())
}

/// Pid file for the child `fileserver`, so a previous instance that was killed
/// without its close handler (e.g. `kill <app>` / crash) does not leave an orphan
/// holding port 44790 and block the next launch.
fn pid_path() -> PathBuf {
    log_path().with_file_name("server.pid")
}

fn kill_stale_server() {
    let path = pid_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(pid) = text.trim().parse::<u32>() else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    // Only kill it if it is alive and is a fileserver (never touch an unrelated pid
    // that reused the number).
    let ps = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output();
    let comm = ps
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if comm.contains("fileserver") {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
        // The old server drains in-flight connections for a while after SIGTERM
        // and keeps its sockets bound until it exits; wait for the process to be
        // gone, then give the OS a moment to release the listening sockets.
        let mut alive = true;
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(100));
            alive = Command::new("ps")
                .args(["-p", &pid.to_string(), "-o", "pid="])
                .output()
                .map(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
                .unwrap_or(false);
            if !alive {
                break;
            }
        }
        if alive {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            std::thread::sleep(Duration::from_millis(300));
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    let _ = std::fs::remove_file(&path);
}

/// True when nothing is listening on `127.0.0.1:44790` anymore (bind probe).
fn local_http_free() -> bool {
    std::net::TcpListener::bind("127.0.0.1:44790").is_ok()
}

fn stop_locked(ctx: &Ctx) {
    if ctx.child.lock().unwrap().is_none() {
        return;
    }
    let _ = std::fs::remove_file(pid_path());
    if let Some(mut c) = ctx.child.lock().unwrap().take() {
        // Ask politely first (SIGTERM) so a file being finalized can complete, then force-kill.
        let pid = c.id().to_string();
        let _ = Command::new("kill").args(["-TERM", &pid]).status();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(2500) {
            if let Ok(Some(_)) = c.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn http_get(_ctx: &Ctx, path: &str) -> String {
    let out = Command::new("curl")
        .args(["-s", "-m", "8", &format!("http://127.0.0.1:44790{}", path)])
        .output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

fn http_post_json(path: &str, payload: &serde_json::Value) -> String {
    let tmp = std::env::temp_dir().join(format!("ps-post-{}.json", uuid_like()));
    let _ = std::fs::write(&tmp, payload.to_string());
    let out = Command::new("curl")
        .args([
            "-s",
            "-m",
            "30",
            "-X",
            "POST",
            "-H",
            "content-type: application/json",
            "--data-binary",
            &format!("@{}", tmp.display()),
            &format!("http://127.0.0.1:44790{}", path),
        ])
        .output();
    let _ = std::fs::remove_file(&tmp);
    out.map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}", n)
}

fn handle_ipc(ctx: &Ctx, body: &str) -> (String, String) {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let id = v["id"].as_str().unwrap_or("").to_string();
    let cmd = v["cmd"].as_str().unwrap_or("");
    let data = match cmd {
        "status" => {
            let running = ctx
                .child
                .lock()
                .unwrap()
                .as_mut()
                .map(|c| matches!(c.try_wait(), Ok(None)))
                .unwrap_or(false);
            let port = *ctx.port.lock().unwrap();
            let cert_dir = ctx.cert_dir.lock().unwrap().clone();
            let https = std::path::Path::new(&cert_dir).join("server.pem").exists();
            let mut url = ctx.lan_url.lock().unwrap().clone();
            if running && !https {
                url = format!("http://{}:{}", lan_ip(), port);
            }
            let accounts = if running {
                let helpers: String = http_get(ctx, "/api/server/info");
                let hv: serde_json::Value = serde_json::from_str(&helpers).unwrap_or_default();
                hv["accounts"].clone()
            } else {
                serde_json::json!([])
            };
            let dest = ctx.dest.lock().unwrap().clone();
            serde_json::json!({
                "running": running, "url": url,
                "local_url": if running { "http://127.0.0.1:44790".to_string() } else { String::new() },
                "dest": dest.clone(), "port": port, "cert_dir": cert_dir.clone(),
                "https": https, "version": env!("CARGO_PKG_VERSION"), "accounts": accounts,
                "free_bytes": free_bytes(&dest), "autostart": *ctx.autostart.lock().unwrap(),
                "cert_not_after": cert_not_after(&cert_dir),
                "models_dir": ctx.models_dir.lock().unwrap().clone()
            })
        }
        "start_server" => {
            let port = v["port"].as_u64().unwrap_or(443) as u16;
            let dest = v["dest"].as_str().unwrap_or("");
            let cert = v["cert_dir"].as_str().unwrap_or("");
            if let Some(a) = v["autostart"].as_bool() {
                *ctx.autostart.lock().unwrap() = a;
            }
            match cmd_start(ctx, port, dest, cert) {
                Ok(()) => {
                    save_config(&serde_json::json!({
                        "dest": ctx.dest.lock().unwrap().clone(), "port": port,
                        "cert_dir": ctx.cert_dir.lock().unwrap().clone(),
                        "autostart": *ctx.autostart.lock().unwrap(),
                        "models_dir": ctx.models_dir.lock().unwrap().clone()
                    }));
                    serde_json::json!({"ok": true})
                }
                Err(e) => serde_json::json!({"ok": false, "error": e}),
            }
        }
        "cert_info" => {
            let dir = ctx.cert_dir.lock().unwrap().clone();
            serde_json::json!({"present": Path::new(&dir).join("server.pem").exists(), "not_after": cert_not_after(&dir)})
        }
        "renew_cert" => {
            let dir = ctx.cert_dir.lock().unwrap().clone();
            match resolve_bundled("scripts/renew-cert.sh") {
                Some(script) => match Command::new("bash").arg(&script).arg(&dir).output() {
                    Ok(o) => {
                        serde_json::json!({"ok": o.status.success(), "not_after": cert_not_after(&dir), "log": String::from_utf8_lossy(&o.stdout).trim().to_string()})
                    }
                    Err(e) => serde_json::json!({"ok": false, "error": e.to_string()}),
                },
                None => serde_json::json!({"ok": false, "error": "renew-cert.sh not found"}),
            }
        }
        "stop_server" => {
            stop_locked(ctx);
            serde_json::json!({"ok": true})
        }
        "qr" => {
            let url = v["url"].as_str().unwrap_or("");
            let enc: String = url
                .bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{:02X}", b)
                    }
                })
                .collect();
            let svg = http_get(ctx, &format!("/api/qr?data={}", enc));
            serde_json::json!({"ok": !svg.is_empty(), "svg": svg})
        }
        "admin_files" => {
            let mut path = String::from("/api/admin/files");
            let mut qs: Vec<String> = Vec::new();
            if let Some(l) = v["limit"].as_u64() {
                qs.push(format!("limit={}", l));
            }
            if let Some(o) = v["offset"].as_u64() {
                qs.push(format!("offset={}", o));
            }
            if !qs.is_empty() {
                path.push('?');
                path.push_str(&qs.join("&"));
            }
            let body = http_get(ctx, &path);
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "usage" => {
            let body = http_get(ctx, "/api/admin/usage");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "quota_get" => {
            let body = http_get(ctx, "/api/admin/quota");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "quota_set" => {
            let tmp = std::env::temp_dir().join(format!("ps-quota-{}.json", uuid_like()));
            let payload = serde_json::json!({
                "total_quota_bytes": v["total_quota_bytes"].as_u64().unwrap_or(0),
                "account_quota_bytes": v["account_quota_bytes"].as_u64().unwrap_or(0),
            });
            let _ = std::fs::write(&tmp, payload.to_string());
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "10",
                    "-X",
                    "POST",
                    "-H",
                    "content-type: application/json",
                    "--data-binary",
                    &format!("@{}", tmp.display()),
                    "http://127.0.0.1:44790/api/admin/quota",
                ])
                .output();
            let _ = std::fs::remove_file(&tmp);
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "quota save failed"}))
        }
        "reels_list" => {
            let body = http_get(ctx, "/api/reels?all=1&limit=30");
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "reels": []}))
        }
        "reels_status" => {
            let body = http_get(ctx, "/api/reels/status");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "reels_generate" => {
            let body = http_post_json("/api/reels/generate", &serde_json::json!({}));
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "generation failed"}))
        }
        "reels_config_get" => {
            let body = http_get(ctx, "/api/admin/reels/config");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "reels_config_set" => {
            // Partial update: forward only the keys the UI edits.
            let mut payload = serde_json::Map::new();
            for k in [
                "enabled",
                "per_day",
                "allow_online_music",
                "music_sources",
                "export_mp4_auto",
            ] {
                if let Some(x) = v.get(k) {
                    payload.insert(k.into(), x.clone());
                }
            }
            let body = http_post_json(
                "/api/admin/reels/config",
                &serde_json::Value::Object(payload),
            );
            serde_json::from_str(&body).unwrap_or_else(
                |_| serde_json::json!({"ok": false, "error": "reels config save failed"}),
            )
        }
        "reels_export" => {
            let id = v["id"].as_str().unwrap_or("");
            if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
                serde_json::json!({"ok": false, "error": "not found"})
            } else {
                let enc: String = id
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                            (b as char).to_string()
                        } else {
                            format!("%{:02X}", b)
                        }
                    })
                    .collect();
                let body = http_post_json(
                    &format!("/api/reels/{}/export", enc),
                    &serde_json::json!({}),
                );
                serde_json::from_str(&body)
                    .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "export failed"}))
            }
        }
        "bin_list" => {
            let body = http_get(ctx, "/api/bin");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "bin_restore" => {
            let id = v["id"].as_str().unwrap_or("");
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "15",
                    "-X",
                    "POST",
                    &format!("http://127.0.0.1:44790/api/bin/{}/restore", id),
                ])
                .output();
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "bin_purge" => {
            let id = v["id"].as_str().unwrap_or("");
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "15",
                    "-X",
                    "DELETE",
                    &format!("http://127.0.0.1:44790/api/bin/{}", id),
                ])
                .output();
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "duplicates" => {
            let body = http_get(ctx, "/api/duplicates");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "pick_folder" => serde_json::json!({"path": cmd_pick_folder()}),
        "pick_files" => {
            let picked: Vec<String> = rfd::FileDialog::new()
                .set_title("Add files to library")
                .pick_files()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect();
            serde_json::json!({"paths": picked})
        }
        "import_files" => {
            let device = v["device"].as_str().unwrap_or("");
            let paths: Vec<String> = v["paths"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let mut results = Vec::new();
            for p in paths {
                let out = Command::new("curl")
                    .args([
                        "-s",
                        "-m",
                        "300",
                        "-F",
                        &format!("device={}", device),
                        "-F",
                        &format!("file=@{}", p),
                        "http://127.0.0.1:44790/api/admin/import",
                    ])
                    .output();
                let body = out
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default();
                let mut r: serde_json::Value = serde_json::from_str(&body)
                    .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "import failed"}));
                if let Some(o) = r.as_object_mut() {
                    o.insert("path".into(), serde_json::json!(p));
                }
                results.push(r);
            }
            serde_json::json!({"ok": true, "results": results})
        }
        "copy" => {
            cmd_copy(v["text"].as_str().unwrap_or(""));
            serde_json::json!({"ok": true})
        }
        "show_logs" => {
            let lp = log_path();
            let content = std::fs::read_to_string(&lp).unwrap_or_default();
            let tail: String = content
                .lines()
                .rev()
                .take(300)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n");
            serde_json::json!({"ok": true, "path": lp.to_string_lossy(), "log": tail})
        }
        "open_logs_folder" => {
            let lp = log_path();
            if let Some(dir) = lp.parent() {
                let _ = Command::new("open").arg(dir).spawn();
            }
            serde_json::json!({"ok": true, "path": lp.to_string_lossy()})
        }
        "open_url" => {
            cmd_open_url(v["url"].as_str().unwrap_or(""));
            serde_json::json!({"ok": true})
        }
        "save_file" => {
            // {device, name, mime, category, data_base64} -> POST to local http admin save
            let tmp = std::env::temp_dir().join(format!("ps-save-{}.json", uuid_like()));
            let body = v["payload"].to_string();
            let _ = std::fs::write(&tmp, body);
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "60",
                    "-X",
                    "POST",
                    "-H",
                    "content-type: application/json",
                    "--data-binary",
                    &format!("@{}", tmp.display()),
                    "http://127.0.0.1:44790/api/admin/save",
                ])
                .output();
            let _ = std::fs::remove_file(&tmp);
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "save failed"}))
        }
        "search_models" => {
            let body = http_get(ctx, "/api/search/models");
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "models": []}))
        }
        "search_pick_folder" => {
            // Folder picker for a model's "existing folder" override.
            match rfd::FileDialog::new()
                .set_title("Choose model folder")
                .pick_folder()
            {
                Some(p) => serde_json::json!({"ok": true, "path": p.to_string_lossy()}),
                None => serde_json::json!({"ok": false}),
            }
        }
        "search_settings_get" => {
            let body = http_get(ctx, "/api/search/settings");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "search_status" => {
            let body = http_get(ctx, "/api/search/status");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "search" => {
            let q = v["q"].as_str().unwrap_or("");
            let kind = v["kind"].as_str().unwrap_or("all");
            let place = v["place"].as_str().unwrap_or("");
            let enc: String = q
                .bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{:02X}", b)
                    }
                })
                .collect();
            let device = v["device"].as_str().unwrap_or("");
            let scope = if device.is_empty() {
                "all=1".to_string()
            } else {
                let denc: String = device
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                            (b as char).to_string()
                        } else {
                            format!("%{:02X}", b)
                        }
                    })
                    .collect();
                format!("device={denc}")
            };
            let place_q = if place.is_empty() {
                String::new()
            } else {
                let penc: String = place
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                            (b as char).to_string()
                        } else {
                            format!("%{:02X}", b)
                        }
                    })
                    .collect();
                format!("&place={penc}")
            };
            let path = format!(
                "/api/search?q={}&{}&kind={}{}&limit=50",
                enc, scope, kind, place_q
            );
            let body = http_get(ctx, &path);
            serde_json::from_str(&body).unwrap_or_else(
                |_| serde_json::json!({"ok": false, "mode": "error", "results": []}),
            )
        }
        "search_voice" => {
            let b64 = v["wav_base64"].as_str().unwrap_or("");
            let kind = v["kind"].as_str().unwrap_or("all");
            let tmp = std::env::temp_dir().join(format!("ps-voice-{}.wav", uuid_like()));
            let ok =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.as_bytes())
                    .map(|bytes| std::fs::write(&tmp, bytes).is_ok())
                    .unwrap_or(false);
            if !ok {
                serde_json::json!({"ok": false, "error": "bad audio"})
            } else {
                let out = Command::new("curl")
                    .args([
                        "-s",
                        "-m",
                        "60",
                        "-X",
                        "POST",
                        "-H",
                        "content-type: audio/wav",
                        "--data-binary",
                        &format!("@{}", tmp.display()),
                        &format!(
                            "http://127.0.0.1:44790/api/search/voice?all=1&kind={}",
                            kind
                        ),
                    ])
                    .output();
                let _ = std::fs::remove_file(&tmp);
                let body = out
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default();
                serde_json::from_str(&body).unwrap_or_else(
                    |_| serde_json::json!({"ok": false, "error": "voice search failed"}),
                )
            }
        }
        "search_model_download" => {
            let id = v["id"].as_str().unwrap_or("");
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "15",
                    "-X",
                    "POST",
                    &format!("http://127.0.0.1:44790/api/search/models/{}/download", id),
                ])
                .output();
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "download failed"}))
        }
        "search_model_remove" => {
            let id = v["id"].as_str().unwrap_or("");
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "15",
                    "-X",
                    "DELETE",
                    &format!("http://127.0.0.1:44790/api/search/models/{}", id),
                ])
                .output();
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "remove failed"}))
        }
        "search_model_cancel" => {
            let id = v["id"].as_str().unwrap_or("");
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "15",
                    "-X",
                    "POST",
                    &format!("http://127.0.0.1:44790/api/search/models/{}/cancel", id),
                ])
                .output();
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "search_faces" => {
            let hash = v["hash"].as_str().unwrap_or("");
            let enc: String = hash
                .bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{:02X}", b)
                    }
                })
                .collect();
            let body = http_get(ctx, &format!("/api/faces?hash={}", enc));
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "faces failed"}))
        }
        "search_faces_tag" => {
            let tmp = std::env::temp_dir().join(format!("ps-facetag-{}.json", uuid_like()));
            let payload = serde_json::json!({
                "hash": v["hash"].as_str().unwrap_or(""),
                "index": v["index"].as_u64().unwrap_or(0),
                "name": v["name"].as_str().unwrap_or(""),
            });
            let _ = std::fs::write(&tmp, payload.to_string());
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "15",
                    "-X",
                    "POST",
                    "-H",
                    "content-type: application/json",
                    "--data-binary",
                    &format!("@{}", tmp.display()),
                    "http://127.0.0.1:44790/api/faces/tag",
                ])
                .output();
            let _ = std::fs::remove_file(&tmp);
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "tag failed"}))
        }
        "search_forget" => {
            let hash = v["hash"].as_str().unwrap_or("");
            let tmp = std::env::temp_dir().join(format!("ps-forget-{}.json", uuid_like()));
            let _ = std::fs::write(&tmp, serde_json::json!({"hash": hash}).to_string());
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "15",
                    "-X",
                    "POST",
                    "-H",
                    "content-type: application/json",
                    "--data-binary",
                    &format!("@{}", tmp.display()),
                    "http://127.0.0.1:44790/api/search/forget",
                ])
                .output();
            let _ = std::fs::remove_file(&tmp);
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "search_settings" => {
            // Forward the full payload (indexing toggle, mirror, per-model folder/
            // repo, external endpoint) to the server's settings endpoint.
            let mut payload = serde_json::Map::new();
            if let Some(on) = v.get("indexing_enabled").and_then(|x| x.as_bool()) {
                payload.insert("indexing_enabled".into(), serde_json::json!(on));
            }
            for k in [
                "hf_base_url",
                "dir",
                "repo_url",
                "base_url",
                "role",
                "ext_model",
            ] {
                if let Some(x) = v.get(k) {
                    payload.insert(k.into(), x.clone());
                }
            }
            // Per-model settings: IPC {"id": model_id, ...} -> {"model_id": ...}
            if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                payload.insert("model_id".into(), serde_json::json!(id));
            }
            let tmp = std::env::temp_dir().join(format!("ps-settings-{}.json", uuid_like()));
            let _ = std::fs::write(&tmp, serde_json::Value::Object(payload).to_string());
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "15",
                    "-X",
                    "POST",
                    "-H",
                    "content-type: application/json",
                    "--data-binary",
                    &format!("@{}", tmp.display()),
                    "http://127.0.0.1:44790/api/search/settings",
                ])
                .output();
            let _ = std::fs::remove_file(&tmp);
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "search_external_test" => {
            let base = v["base_url"].as_str().unwrap_or("");
            let model = v["model"].as_str().unwrap_or("");
            let key = v["api_key"].as_str().unwrap_or("");
            let tmp = std::env::temp_dir().join(format!("ps-exttest-{}.json", uuid_like()));
            let _ = std::fs::write(
                &tmp,
                serde_json::json!({"base_url": base, "model": model, "api_key": key}).to_string(),
            );
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "20",
                    "-X",
                    "POST",
                    "-H",
                    "content-type: application/json",
                    "--data-binary",
                    &format!("@{}", tmp.display()),
                    "http://127.0.0.1:44790/api/search/external/test",
                ])
                .output();
            let _ = std::fs::remove_file(&tmp);
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body)
                .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "test failed"}))
        }
        "search_reindex" => {
            let out = Command::new("curl")
                .args([
                    "-s",
                    "-m",
                    "15",
                    "-X",
                    "POST",
                    "http://127.0.0.1:44790/api/search/reindex",
                ])
                .output();
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "choose_models_folder" => {
            if let Some(dir) = cmd_pick_folder() {
                *ctx.models_dir.lock().unwrap() = dir.clone();
                let port = *ctx.port.lock().unwrap();
                let dest = ctx.dest.lock().unwrap().clone();
                let cert = ctx.cert_dir.lock().unwrap().clone();
                let autostart = *ctx.autostart.lock().unwrap();
                let running = ctx.child.lock().unwrap().is_some();
                if running {
                    let _ = cmd_start(ctx, port, &dest, &cert);
                }
                save_config(&serde_json::json!({
                    "dest": dest, "port": port, "cert_dir": cert, "autostart": autostart,
                    "models_dir": dir
                }));
                serde_json::json!({"ok": true, "path": dir})
            } else {
                serde_json::json!({"ok": false})
            }
        }
        "delete_file" => {
            let dev = v["device"].as_str().unwrap_or("");
            let stored = v["stored"].as_str().unwrap_or("");
            let port = *ctx.port.lock().unwrap();
            let out = Command::new("curl")
                .args([
                    "-sk",
                    "-m",
                    "5",
                    "-X",
                    "DELETE",
                    "-H",
                    &format!("x-device: {}", dev),
                    &format!("{}/api/files/{}", local_base(port), stored),
                ])
                .output();
            let body = out
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        _ => serde_json::json!({"error": "unknown command"}),
    };
    (id, data.to_string())
}

fn main() -> wry::Result<()> {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("PhotoSync Desktop {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let cfg = load_config();
    let dest = cfg["dest"]
        .as_str()
        .filter(|d| !d.is_empty())
        .map(|d| d.to_string())
        .unwrap_or_else(|| default_dest().to_string_lossy().to_string());
    let port = cfg["port"].as_u64().unwrap_or(443) as u16;
    let autostart = cfg["autostart"].as_bool().unwrap_or(true);
    let models_dir = cfg["models_dir"]
        .as_str()
        .filter(|d| !d.is_empty())
        .map(|d| d.to_string())
        .unwrap_or_else(default_models_dir);
    let ctx = Arc::new(Ctx {
        child: Mutex::new(None),
        dest: Mutex::new(dest),
        cert_dir: Mutex::new("certs".into()),
        port: Mutex::new(port),
        lan_url: Mutex::new(String::new()),
        autostart: Mutex::new(autostart),
        models_dir: Mutex::new(models_dir),
    });

    // Resolve desktop/index.html and certs/ from the .app bundle (Resources) or workspace.
    let html = read_bundled("desktop/index.html")
        .unwrap_or_else(|| "<h1>desktop/index.html missing</h1>".into());
    let cfg_cert = cfg["cert_dir"]
        .as_str()
        .filter(|c| !c.is_empty())
        .map(|c| c.to_string());
    if let Some(certs) = cfg_cert {
        *ctx.cert_dir.lock().unwrap() = certs;
    } else if let Some(certs) = resolve_bundled("certs") {
        *ctx.cert_dir.lock().unwrap() = certs.to_string_lossy().to_string();
    }

    let event_loop: EventLoop<()> = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Photo Sync Desktop")
        .with_inner_size(tao::dpi::LogicalSize::new(1120.0, 760.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(880.0, 600.0))
        .build(&event_loop)
        .expect("window");

    let ipc_ctx = ctx.clone();
    let builder = WebViewBuilder::new()
        .with_html(&html)
        .with_permission_handler(|kind| match kind {
            // Voice search needs the microphone; nothing else is requested.
            PermissionKind::Microphone => PermissionResponse::Allow,
            _ => PermissionResponse::Default,
        })
        .with_devtools(true)
        .with_drag_drop_handler(|ev: wry::DragDropEvent| {
            if let wry::DragDropEvent::Drop { paths, .. } = ev {
                let ps: Vec<String> = paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect();
                let js = format!(
                    "window.__onDrop && window.__onDrop({});",
                    serde_json::to_string(&ps).unwrap_or_default()
                );
                PENDING.lock().unwrap().push(js);
            }
            true
        })
        .with_ipc_handler(move |req: Request<String>| {
            let ctx = ipc_ctx.clone();
            let body = req.body().to_string();
            // Handle off the UI thread: start/restart polls for health up to 12 s and
            // status shells out to curl; blocking here froze the webview.
            std::thread::spawn(move || {
                let (id, data) = handle_ipc(&ctx, &body);
                let js = format!(
                    "window.__ipcResult({}, {});",
                    serde_json::to_string(&id).unwrap_or_default(),
                    data
                );
                PENDING.lock().unwrap().push(js);
            });
        });
    let webview = build_webview(builder, &window).expect("webview");

    // The page was loaded with loadHTMLString (opaque origin, not a secure context),
    // so navigator.mediaDevices is unavailable and the mic hidden. Once the loopback
    // listener answers, navigate to http://127.0.0.1:44790/desktop — a secure
    // context — so voice search works. Re-checks after a server restart.
    {
        let nav = ctx.clone();
        std::thread::spawn(move || {
            let mut navigated = false;
            loop {
                std::thread::sleep(Duration::from_millis(700));
                let running = nav
                    .child
                    .lock()
                    .unwrap()
                    .as_mut()
                    .map(|c| matches!(c.try_wait(), Ok(None)))
                    .unwrap_or(false);
                if running && !navigated {
                    let out = Command::new("curl")
                        .args([
                            "-s",
                            "-m",
                            "2",
                            "-o",
                            "/dev/null",
                            "-w",
                            "%{http_code}",
                            "http://127.0.0.1:44790/desktop",
                        ])
                        .output();
                    if let Ok(o) = out {
                        if String::from_utf8_lossy(&o.stdout).trim() == "200" {
                            navigated = true;
                            PENDING.lock().unwrap().push(
                                "window.__psNavigateSecure && window.__psNavigateSecure();"
                                    .to_string(),
                            );
                        }
                    }
                } else if !running {
                    navigated = false;
                }
            }
        });
    }

    // Single-click: bring the server up automatically unless --no-autostart.
    if autostart && !std::env::args().any(|a| a == "--no-autostart") {
        let start_ctx = ctx.clone();
        std::thread::spawn(move || {
            let certs = start_ctx.cert_dir.lock().unwrap().clone();
            let dest = start_ctx.dest.lock().unwrap().clone();
            let port = *start_ctx.port.lock().unwrap();
            if let Err(e) = cmd_start(&start_ctx, port, &dest, &certs) {
                eprintln!("autostart failed: {}", e);
            }
        });
    }

    // Poll queued IPC results and evaluate them in the webview (runs on the UI thread).
    let pending_handle = std::thread::spawn(move || {
        // no-op placeholder; results are drained in the event loop below
    });
    let _ = pending_handle;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(60));
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                stop_locked(&ctx);
                *control_flow = ControlFlow::Exit;
            }
            Event::NewEvents(_) => {
                let mut q = PENDING.lock().unwrap();
                for js in q.drain(..) {
                    let _ = webview.evaluate_script(&js);
                }
            }
            _ => {}
        }
    });
}

static PENDING: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(target_os = "macos")]
fn build_webview(
    builder: WebViewBuilder<'_>,
    window: &tao::window::Window,
) -> wry::Result<wry::WebView> {
    builder.build(window)
}

#[cfg(not(target_os = "macos"))]
fn build_webview(
    builder: WebViewBuilder<'static>,
    window: &tao::window::Window,
) -> wry::Result<wry::WebView> {
    use tao::platform::unix::WindowExtUnix;
    use wry::WebViewBuilderExtUnix;
    let vbox = window.default_vbox().unwrap();
    builder.build_gtk(vbox)
}
