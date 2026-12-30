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
use wry::{http::Request, WebViewBuilder};

struct Ctx {
    child: Mutex<Option<Child>>,
    dest: Mutex<String>,
    cert_dir: Mutex<String>,
    port: Mutex<u16>,
    lan_url: Mutex<String>,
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
    bundled_candidates(rel).into_iter().find_map(|p| std::fs::read_to_string(p).ok())
}

fn resolve_bundled(rel: &str) -> Option<PathBuf> {
    bundled_candidates(rel).into_iter().find(|p| p.exists())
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
            .args(["-sk", "-m", "2", "-o", "/dev/null", "-w", "%{http_code}", &format!("{}/api/health", local_base(port))])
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
    rfd::FileDialog::new().set_title("Choose storage folder").pick_folder().map(|p| p.to_string_lossy().to_string())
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
    stop_locked(ctx);
    let dest = if dest.is_empty() { default_dest().to_string_lossy().to_string() } else { dest.to_string() };
    let _ = std::fs::create_dir_all(&dest);
    let bin = server_binary();
    let cert_dir = if cert_dir.is_empty() { "certs".to_string() } else { cert_dir.to_string() };
    let cert_path = std::fs::canonicalize(&cert_dir).unwrap_or_else(|_| PathBuf::from(&cert_dir));
    let mut cmd = Command::new(&bin);
    cmd.args(["--port", &port.to_string(), "--dest", &dest, "--cert-dir", &cert_path.to_string_lossy(), "--local-http", "44790"]);
    if let Some(assets) = resolve_bundled("assets") {
        cmd.args(["--index", &assets.join("index.html").to_string_lossy()]);
    }
    if !cert_path.join("server.pem").exists() {
        cmd.arg("--http");
    }
    cmd.env("RUST_LOG", "warn").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let child = cmd.spawn().map_err(|e| format!("spawn {}: {}", bin.display(), e))?;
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
    let url = format!("https://{}.my.local-ip.co{}", dashed, if port == 443 { String::new() } else { format!(":{}", port) });
    *ctx.lan_url.lock().unwrap() = url;
    Ok(())
}

fn stop_locked(ctx: &Ctx) {
    if let Some(mut c) = ctx.child.lock().unwrap().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn http_get(ctx: &Ctx, path: &str) -> String {
    let out = Command::new("curl").args(["-s", "-m", "8", &format!("http://127.0.0.1:44790{}", path)]).output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:x}", n)
}

fn handle_ipc(ctx: &Ctx, body: &str) -> (String, String) {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let id = v["id"].as_str().unwrap_or("").to_string();
    let cmd = v["cmd"].as_str().unwrap_or("");
    let data = match cmd {
        "status" => {
            let running = ctx.child.lock().unwrap().as_mut().map(|c| matches!(c.try_wait(), Ok(None))).unwrap_or(false);
            let helpers: String = http_get(ctx, "/api/server/info");
            let hv: serde_json::Value = serde_json::from_str(&helpers).unwrap_or_default();
            let accounts = if running { hv["accounts"].clone() } else { serde_json::json!([]) };
            let port = *ctx.port.lock().unwrap();
            serde_json::json!({
                "running": running, "url": ctx.lan_url.lock().unwrap().clone(),
                "local_url": if running { "http://127.0.0.1:44790".to_string() } else { String::new() },
                "dest": ctx.dest.lock().unwrap().clone(), "port": port, "accounts": accounts
            })
        }
        "start_server" => {
            let port = v["port"].as_u64().unwrap_or(443) as u16;
            let dest = v["dest"].as_str().unwrap_or("");
            let cert = v["cert_dir"].as_str().unwrap_or("");
            match cmd_start(ctx, port, dest, cert) {
                Ok(()) => serde_json::json!({"ok": true}),
                Err(e) => serde_json::json!({"ok": false, "error": e}),
            }
        }
        "stop_server" => { stop_locked(ctx); serde_json::json!({"ok": true}) }
        "qr" => {
            let url = v["url"].as_str().unwrap_or("");
            let enc: String = url.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect();
            let svg = http_get(ctx, &format!("/api/qr?data={}", enc));
            serde_json::json!({"ok": !svg.is_empty(), "svg": svg})
        }
        "admin_files" => {
            let body = http_get(ctx, "/api/admin/files");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "bin_list" => {
            let body = http_get(ctx, "/api/bin");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "bin_restore" => {
            let id = v["id"].as_str().unwrap_or("");
            let out = Command::new("curl")
                .args(["-s", "-m", "15", "-X", "POST", &format!("http://127.0.0.1:44790/api/bin/{}/restore", id)])
                .output();
            let body = out.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "bin_purge" => {
            let id = v["id"].as_str().unwrap_or("");
            let out = Command::new("curl")
                .args(["-s", "-m", "15", "-X", "DELETE", &format!("http://127.0.0.1:44790/api/bin/{}", id)])
                .output();
            let body = out.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "duplicates" => {
            let body = http_get(ctx, "/api/duplicates");
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        "pick_folder" => serde_json::json!({"path": cmd_pick_folder()}),
        "copy" => { cmd_copy(v["text"].as_str().unwrap_or("")); serde_json::json!({"ok": true}) }
        "open_url" => { cmd_open_url(v["url"].as_str().unwrap_or("")); serde_json::json!({"ok": true}) }
        "save_file" => {
            // {device, name, mime, category, data_base64} -> POST to local http admin save
            let tmp = std::env::temp_dir().join(format!("ps-save-{}.json", uuid_like()));
            let body = v["payload"].to_string();
            let _ = std::fs::write(&tmp, body);
            let out = Command::new("curl")
                .args(["-s", "-m", "60", "-X", "POST", "-H", "content-type: application/json", "--data-binary", &format!("@{}", tmp.display()), "http://127.0.0.1:44790/api/admin/save"])
                .output();
            let _ = std::fs::remove_file(&tmp);
            let body = out.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false, "error": "save failed"}))
        }
        "delete_file" => {
            let dev = v["device"].as_str().unwrap_or("");
            let stored = v["stored"].as_str().unwrap_or("");
            let port = *ctx.port.lock().unwrap();
            let out = Command::new("curl")
                .args(["-sk", "-m", "5", "-X", "DELETE", "-H", &format!("x-device: {}", dev), &format!("{}/api/files/{}", local_base(port), stored)])
                .output();
            let body = out.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
            serde_json::from_str(&body).unwrap_or_else(|_| serde_json::json!({"ok": false}))
        }
        _ => serde_json::json!({"error": "unknown command"}),
    };
    (id, data.to_string())
}

fn main() -> wry::Result<()> {
    let dest = default_dest().to_string_lossy().to_string();
    let ctx = Arc::new(Ctx {
        child: Mutex::new(None),
        dest: Mutex::new(dest),
        cert_dir: Mutex::new("certs".into()),
        port: Mutex::new(443),
        lan_url: Mutex::new(String::new()),
    });

    // Resolve desktop/index.html and certs/ from the .app bundle (Resources) or workspace.
    let html = read_bundled("desktop/index.html")
        .unwrap_or_else(|| "<h1>desktop/index.html missing</h1>".into());
    if let Some(certs) = resolve_bundled("certs") {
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
        .with_devtools(true)
        .with_ipc_handler(move |req: Request<String>| {
            let (id, data) = handle_ipc(&ipc_ctx, req.body());
            let js = format!("window.__ipcResult({}, {});", serde_json::to_string(&id).unwrap_or_default(), data);
            // The webview handle is not available in this closure; the script is queued
            // through a global and executed by the polling timer injected in the page.
            PENDING.lock().unwrap().push(js);
        });
    let webview = build_webview(builder, &window).expect("webview");

    // Single-click: bring the server up automatically unless --no-autostart.
    if !std::env::args().any(|a| a == "--no-autostart") {
        let start_ctx = ctx.clone();
        std::thread::spawn(move || {
            let certs = start_ctx.cert_dir.lock().unwrap().clone();
            let dest = start_ctx.dest.lock().unwrap().clone();
            if let Err(e) = cmd_start(&start_ctx, 443, &dest, &certs) {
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
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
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
fn build_webview(builder: WebViewBuilder<'_>, window: &tao::window::Window) -> wry::Result<wry::WebView> {
    builder.build(window)
}

#[cfg(not(target_os = "macos"))]
fn build_webview(builder: WebViewBuilder<'static>, window: &tao::window::Window) -> wry::Result<wry::WebView> {
    use tao::platform::unix::WindowExtUnix;
    use wry::WebViewBuilderExtUnix;
    let vbox = window.default_vbox().unwrap();
    builder.build_gtk(vbox)
}
