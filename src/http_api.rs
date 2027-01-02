//! HTTP routes: web UI, health, login, streaming multipart upload, download,
//! list, plus gRPC / gRPC-Web unary RPCs on the same router.

use bytes::Bytes;
use salvo::http::{HeaderMap, HeaderValue, StatusCode};
use salvo::prelude::*;
use salvo::Request;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

use crate::proto::fs as pfs;
use crate::store::{ChunkOutcome, LoginError, Store};

pub struct AppState {
    pub store: Arc<Store>,
    pub index_path: PathBuf,
    pub search: Option<Arc<crate::search::SearchEngine>>,
    pub reels: Option<Arc<crate::reels::ReelsEngine>>,
}

impl AppState {
    fn store(&self) -> &Store {
        &self.store
    }
}

static APP_STATE: std::sync::OnceLock<AppState> = std::sync::OnceLock::new();

pub fn init_state(state: AppState) {
    let _ = APP_STATE.set(state);
}

fn state(_depot: &Depot) -> &'static AppState {
    APP_STATE.get().expect("AppState missing")
}

fn cors(res: &mut Response) {
    let h = res.headers_mut();
    h.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    h.insert(
        "access-control-allow-methods",
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    h.insert(
        "access-control-allow-headers",
        HeaderValue::from_static("content-type, x-device, grpc-timeout, x-grpc-web, x-user-agent"),
    );
    h.insert(
        "access-control-expose-headers",
        HeaderValue::from_static("grpc-status, grpc-message, content-type, x-http-version"),
    );
    h.insert(
        "access-control-allow-private-network",
        HeaderValue::from_static("true"),
    );
}

/// Largest single multipart upload (chunked gRPC-Web uploads are the path for larger files).
const MAX_UPLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;

fn json_resp(res: &mut Response, status: StatusCode, value: Value) {
    cors(res);
    res.status_code(status);
    res.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    res.render(serde_json::to_string(&value).unwrap_or_default());
}

/// Caller identity: a `Login` token (POST /api/login or /api/register response)
/// sent as `Authorization: Bearer <token>`, `X-Auth-Token`, or `?token=` (media
/// tags cannot set headers). `X-Device`/`?device=` alone is not authentication.
fn bearer_token(req: &Request) -> String {
    if let Some(v) = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
    {
        if let Some(t) = v
            .strip_prefix("Bearer ")
            .or_else(|| v.strip_prefix("bearer "))
        {
            return t.trim().to_string();
        }
    }
    if let Some(v) = req
        .headers()
        .get("x-auth-token")
        .and_then(|v| v.to_str().ok())
    {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    // HttpOnly session cookie: media/img tags and top-level downloads carry it
    // without putting the token into URLs or JS-readable storage.
    if let Some(c) = req.headers().get("cookie").and_then(|v| v.to_str().ok()) {
        for part in c.split(';') {
            if let Some(v) = part.trim().strip_prefix("ps_session=") {
                if !v.is_empty() {
                    return v.to_string();
                }
            }
        }
    }
    req.uri()
        .query()
        .and_then(|q| urllib::parse_query(q).get("token").cloned())
        .unwrap_or_default()
}

/// Query param or header value (url-decoded).
fn q_or_header(req: &Request, name: &str, header: &str) -> String {
    if let Some(q) = req.uri().query() {
        if let Some(v) = urllib::parse_query(q).get(name) {
            return v.clone();
        }
    }
    req.headers()
        .get(header)
        .and_then(|v| v.to_str().ok())
        .map(urlencoding_decode)
        .unwrap_or_default()
}

/// The authenticated account slug, or None (caller must answer 401).
fn auth_slug(req: &Request, depot: &Depot) -> Option<String> {
    state(depot).store().slug_for_token(&bearer_token(req))
}

/// Resolve the account a request acts on. An authenticated user is pinned to
/// their own slug; `X-Device`/`?device=` may only name that same account (or its
/// login name). Loopback clients (desktop shell) may address any account.
fn device_from<'a>(
    req: &'a Request,
    depot: &'a Depot,
) -> Result<(String, &'a Store), (StatusCode, &'static str)> {
    let st = state(depot);
    let slug_auth = auth_slug(req, depot);
    let want = q_or_header(req, "device", "x-device");
    if let Some(slug) = slug_auth {
        if want.is_empty() {
            return Ok((slug, st.store()));
        }
        if let Some(s) = st.store().slug_for_device(&want) {
            if s == slug {
                return Ok((slug, st.store()));
            }
        }
        return Err((StatusCode::FORBIDDEN, "forbidden"));
    }
    // No session: only the local desktop shell (loopback) may act by account name.
    if is_loopback(req) && !want.is_empty() {
        if let Some(s) = st.store().slug_for_device(&want) {
            return Ok((s, st.store()));
        }
        return Err((StatusCode::BAD_REQUEST, "unknown device"));
    }
    Err((StatusCode::UNAUTHORIZED, "login required"))
}

/// Resolve the account for a READ (download/view): any logged-in user or the
/// loopback desktop may read any account in the fully shared library.
fn readable_account<'a>(
    req: &'a Request,
    depot: &'a Depot,
) -> Result<(String, &'a Store), (StatusCode, &'static str)> {
    let st = state(depot);
    let logged_in = auth_slug(req, depot);
    if logged_in.is_none() && !is_loopback(req) {
        return Err((StatusCode::UNAUTHORIZED, "login required"));
    }
    let want = q_or_header(req, "device", "x-device");
    if want.is_empty() {
        return match logged_in {
            Some(slug) => Ok((slug, st.store())),
            None => Err((StatusCode::BAD_REQUEST, "missing device")),
        };
    }
    match st.store().slug_for_device(&want) {
        Some(s) => Ok((s, st.store())),
        None => Err((StatusCode::BAD_REQUEST, "unknown device")),
    }
}

/// Standard error response for `device_from` failures.
fn auth_err(res: &mut Response, e: (StatusCode, &'static str)) {
    json_resp(
        res,
        e.0,
        json!({"ok": false, "error": e.1, "message": if e.0 == StatusCode::UNAUTHORIZED { "Please log in." } else if e.0 == StatusCode::FORBIDDEN { "Not your account." } else { "Unknown account." }}),
    );
}

/// Authorize a bin item action: the owner may act on it; loopback (desktop) may act on any.
fn bin_allowed(
    req: &Request,
    depot: &Depot,
    id: &str,
) -> Result<Option<String>, (StatusCode, &'static str)> {
    let st = state(depot);
    if auth_slug(req, depot).is_some() || is_loopback(req) {
        return Ok(st.store().bin_owner(id));
    }
    Err((StatusCode::UNAUTHORIZED, "login required"))
}

/// gRPC/WebSocket-style account resolution: bearer token wins; loopback may
/// address any account by name.
fn grpc_account(req: &Request, depot: &Depot, device: &str) -> Result<String, &'static str> {
    let st = state(depot);
    if let Some(slug) = auth_slug(req, depot) {
        if device.is_empty() {
            return Ok(slug);
        }
        if let Some(s) = st.store().slug_for_device(device) {
            if s == slug {
                return Ok(slug);
            }
        }
        return Err("forbidden");
    }
    if is_loopback(req) && !device.is_empty() {
        return st.store().slug_for_device(device).ok_or("unknown device");
    }
    Err("login required")
}

fn urlencoding_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        if b[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Response hardening applied to every route: no MIME sniffing, no framing,
/// no referrer leak; HTML pages get a CSP (inline scripts/styles are required by
/// the self-contained UI; images/media come from self + blob; no eval).
struct SecurityHeaders;

#[async_trait]
impl Handler for SecurityHeaders {
    async fn handle(
        &self,
        req: &mut Request,
        depot: &mut Depot,
        res: &mut Response,
        ctrl: &mut FlowCtrl,
    ) {
        ctrl.call_next(req, depot, res).await;
        let is_html = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.starts_with("text/html"))
            .unwrap_or(false);
        let h = res.headers_mut();
        h.insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
        h.insert("x-frame-options", HeaderValue::from_static("DENY"));
        h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
        h.insert(
            "permissions-policy",
            HeaderValue::from_static("camera=(), geolocation=(), microphone=(self)"),
        );
        if req.scheme() == &http::uri::Scheme::HTTPS {
            h.insert(
                "strict-transport-security",
                HeaderValue::from_static("max-age=31536000"),
            );
        }
        if is_html {
            // Inline script/style are part of both self-contained UIs; everything
            // else is same-origin (the desktop page also loads the editor script
            // from its own loopback origin, which is 'self' there).
            h.insert(
                "content-security-policy",
                HeaderValue::from_static(
                    "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; connect-src 'self'; frame-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
                ),
            );
        }
    }
}

pub fn router(state: AppState) -> Router {
    init_state(state);
    Router::new()
        .hoop(SecurityHeaders)
        .push(
            Router::with_path("/")
                .get(index_handler)
                .options(options_handler)
                .push(Router::with_path("api/health").get(health_handler))
                .push(Router::with_path("favicon.svg").get(static_asset_handler))
                .push(Router::with_path("icon-192.png").get(static_asset_handler))
                .push(Router::with_path("icon-512.png").get(static_asset_handler))
                .push(Router::with_path("apple-touch-icon.png").get(static_asset_handler))
                .push(Router::with_path("photo-editor.js").get(static_asset_handler))
                .push(Router::with_path("desktop").get(desktop_page_handler))
                .push(Router::with_path("desktop/index.html").get(desktop_page_handler))
                .push(Router::with_path("music").get(music_page_handler))
                .push(Router::with_path("manifest.webmanifest").get(static_asset_handler))
                .push(Router::with_path("sw.js").get(static_asset_handler))
                .push(Router::with_path("share").post(share_fallback_handler))
                .push(Router::with_path("api/register").post(register_handler))
                .push(Router::with_path("api/login").post(login_handler))
                .push(Router::with_path("api/logout").post(logout_handler))
                .push(Router::with_path("api/me").get(me_handler))
                .push(Router::with_path("api/upload").post(upload_handler))
                .push(Router::with_path("api/files").get(files_handler))
                .push(Router::with_path("api/received").get(received_handler))
                .push(Router::with_path("api/download/{name}").get(download_handler))
                .push(Router::with_path("api/thumb/{name}").get(thumb_handler))
                .push(Router::with_path("api/duplicates").get(duplicates_handler))
                .push(Router::with_path("api/accounts").get(accounts_handler))
                .push(Router::with_path("api/server/info").get(server_info_handler))
                .push(Router::with_path("api/admin/files").get(admin_files_handler))
                .push(Router::with_path("api/qr").get(qr_handler))
                .push(Router::with_path("api/search").get(search_handler))
                .push(Router::with_path("api/search/voice").post(search_voice_handler))
                .push(
                    Router::with_path("api/search/voice/stream").post(search_voice_stream_handler),
                )
                .push(Router::with_path("api/search/status").get(search_status_handler))
                .push(Router::with_path("api/search/models").get(search_models_handler))
                .push(
                    Router::with_path("api/search/models/{id}/download")
                        .post(search_model_download_handler),
                )
                .push(
                    Router::with_path("api/search/models/{id}/cancel")
                        .post(search_model_cancel_handler),
                )
                .push(
                    Router::with_path("api/search/models/{id}").delete(search_model_remove_handler),
                )
                .push(
                    Router::with_path("api/search/settings")
                        .get(search_settings_get_handler)
                        .post(search_settings_post_handler),
                )
                .push(
                    Router::with_path("api/search/external/test")
                        .post(search_external_test_handler),
                )
                .push(Router::with_path("api/search/forget").post(search_forget_handler))
                .push(Router::with_path("api/faces").get(faces_get_handler))
                .push(Router::with_path("api/faces/tag").post(faces_tag_handler))
                .push(Router::with_path("api/faces/crop").get(face_crop_handler))
                .push(Router::with_path("api/faces/people").get(people_list_handler))
                .push(Router::with_path("api/faces/people/{id}").delete(people_delete_handler))
                .push(Router::with_path("api/geo").get(geo_get_handler))
                .push(Router::with_path("api/geo/places").get(geo_places_handler))
                .push(Router::with_path("api/geo/near").get(geo_near_handler))
                .push(Router::with_path("api/search/reindex").post(search_reindex_handler))
                .push(
                    Router::with_path("api/admin/quota")
                        .get(quota_get_handler)
                        .post(quota_set_handler),
                )
                .push(Router::with_path("api/admin/usage").get(usage_handler))
                .push(Router::with_path("api/admin/save").post(admin_save_handler))
                .push(Router::with_path("api/admin/import").post(admin_import_handler))
                // Static reels paths are registered before api/reels/{id}.
                .push(Router::with_path("api/reels").get(reels_list_handler))
                .push(Router::with_path("api/reels/generate").post(reels_generate_handler))
                .push(Router::with_path("api/reels/music").get(reels_music_handler))
                .push(Router::with_path("api/reels/music/all.zip").get(reels_music_zip_handler))
                .push(Router::with_path("api/reels/music/play").post(reels_music_play_handler))
                .push(
                    Router::with_path("api/reels/music/playlists")
                        .get(reels_music_playlists_handler)
                        .post(reels_music_playlists_handler)
                        .delete(reels_music_playlists_handler),
                )
                .push(Router::with_path("api/reels/music/{id}").get(reels_music_track_handler))
                .push(Router::with_path("api/reels/status").get(reels_status_handler))
                .push(Router::with_path("api/reels/{id}").get(reels_detail_handler))
                .push(Router::with_path("api/reels/{id}/save").post(reels_save_handler))
                .push(Router::with_path("api/reels/{id}/remove").post(reels_remove_handler))
                .push(Router::with_path("api/reels/{id}/restore").post(reels_restore_handler))
                .push(
                    Router::with_path("api/reels/{id}/audio")
                        .get(reels_audio_get_handler)
                        .post(reels_audio_handler),
                )
                .push(Router::with_path("api/reels/{id}/export").post(reels_export_handler))
                .push(Router::with_path("api/reels/{id}/mp4").get(reels_mp4_handler))
                .push(
                    Router::with_path("api/admin/reels/config")
                        .get(reels_config_get_handler)
                        .post(reels_config_post_handler),
                )
                .push(Router::with_path("api/files/{name}").delete(delete_file_handler))
                .push(
                    Router::with_path("api/bin")
                        .get(bin_list_handler)
                        .post(bin_bulk_delete_handler),
                )
                .push(Router::with_path("api/bin/{id}/restore").post(bin_restore_handler))
                .push(Router::with_path("api/bin/{id}").delete(bin_purge_handler))
                .push(Router::with_path("api/bin/{id}/preview").get(bin_preview_handler))
                .push(Router::with_path("fs.Files/UploadChunk").post(grpc_upload_chunk))
                .push(Router::with_path("fs.Files/CancelUpload").post(grpc_cancel_upload))
                .push(Router::with_path("fs.Files/ListFiles").post(grpc_list_files))
                .push(Router::with_path("fs.Files/{method}").post(grpc_unknown)),
        )
        .options(options_handler)
}

#[handler]
async fn options_handler(res: &mut Response) {
    cors(res);
    res.status_code(StatusCode::NO_CONTENT);
}

#[handler]
async fn index_handler(depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    match tokio::fs::read(&st.index_path).await {
        Ok(bytes) => {
            cors(res);
            res.headers_mut().insert(
                "content-type",
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            res.headers_mut()
                .insert("cache-control", HeaderValue::from_static("no-store"));
            res.render(Bytes::from(bytes));
        }
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": format!("index not found: {}", e)}),
        ),
    }
}

static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Simple in-memory login rate limiter: per-IP consecutive failures with a 30 s lockout.
struct LoginGuard {
    failures: std::collections::HashMap<String, (u32, std::time::Instant)>,
}
static LOGIN_GUARD: std::sync::OnceLock<std::sync::Mutex<LoginGuard>> = std::sync::OnceLock::new();
const LOGIN_MAX_FAILURES: u32 = 10;
const LOGIN_LOCKOUT_SECS: u64 = 30;

fn client_ip(req: &Request) -> String {
    req.remote_addr()
        .ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn login_locked(ip: &str) -> Result<(), u64> {
    let g = LOGIN_GUARD.get_or_init(|| {
        std::sync::Mutex::new(LoginGuard {
            failures: std::collections::HashMap::new(),
        })
    });
    let mut g = g.lock().unwrap();
    if let Some((n, until)) = g.failures.get(ip) {
        if *n >= LOGIN_MAX_FAILURES {
            let now = std::time::Instant::now();
            if now < *until {
                return Err((*until - now).as_secs().max(1));
            }
            g.failures.remove(ip);
        }
    }
    Ok(())
}

fn login_failed(ip: &str) {
    let g = LOGIN_GUARD.get_or_init(|| {
        std::sync::Mutex::new(LoginGuard {
            failures: std::collections::HashMap::new(),
        })
    });
    let mut g = g.lock().unwrap();
    let e = g
        .failures
        .entry(ip.to_string())
        .or_insert((0, std::time::Instant::now()));
    e.0 += 1;
    if e.0 >= LOGIN_MAX_FAILURES {
        e.1 = std::time::Instant::now() + std::time::Duration::from_secs(LOGIN_LOCKOUT_SECS);
    }
}

fn login_ok(ip: &str) {
    if let Some(g) = LOGIN_GUARD.get() {
        if let Ok(mut g) = g.lock() {
            g.failures.remove(ip);
        }
    }
}

fn disk_free_bytes_uncached(path: &std::path::Path) -> Option<u64> {
    let out = std::process::Command::new("df")
        .args(["-k", &path.to_string_lossy()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().nth(1)?;
    let avail: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    Some(avail * 1024)
}

/// Cached free-disk lookup (5 s TTL) so a chunked upload does not spawn `df` per chunk.
fn disk_free_bytes(path: &std::path::Path) -> Option<u64> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    type DiskCache = Mutex<Option<(Instant, Option<u64>)>>;
    static CACHE: std::sync::OnceLock<DiskCache> = std::sync::OnceLock::new();
    let cell = CACHE.get_or_init(|| Mutex::new(None));
    let mut g = cell.lock().unwrap();
    if let Some((at, val)) = *g {
        if at.elapsed() < Duration::from_secs(5) {
            return val;
        }
    }
    let val = disk_free_bytes_uncached(path);
    *g = Some((Instant::now(), val));
    val
}

#[handler]
async fn health_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let started = START.get_or_init(std::time::Instant::now);
    json_resp(
        res,
        StatusCode::OK,
        json!({
            "ok": true,
            "files_dir": st.store().dest().join("devices").to_string_lossy(),
            "transports": ["quic", "grpc-web", "http"],
            "grpc_web": true,
            "uptime_secs": started.elapsed().as_secs(),
            "free_bytes": disk_free_bytes(st.store().dest()),
            "search": st.search.is_some(),
        }),
    );
    let ver = match req.version() {
        salvo::http::Version::HTTP_3 => "h3",
        salvo::http::Version::HTTP_2 => "h2",
        _ => "http/1.1",
    };
    if let Ok(v) = HeaderValue::from_str(ver) {
        res.headers_mut().insert("x-http-version", v);
    }
}

#[handler]
async fn share_fallback_handler(res: &mut Response) {
    // Reached only when the service worker could not intercept POST /share.
    res.status_code(StatusCode::SEE_OTHER);
    res.headers_mut().insert(
        "location",
        HeaderValue::from_static("/?share_unsupported=1"),
    );
}

/// Desktop shell page, served over the loopback listener so the webview gets a
/// secure context (`http://127.0.0.1` is secure) — required for getUserMedia.
#[handler]
async fn desktop_page_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    // Candidates: next to the phone UI (assets/../desktop), next to the exe,
    // ../Resources/desktop (macOS .app), cwd/desktop.
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Some(dir) = st.index_path.parent() {
        cands.push(dir.join("desktop").join("index.html"));
        if let Some(parent) = dir.parent() {
            cands.push(parent.join("desktop").join("index.html"));
            cands.push(parent.join("Resources").join("desktop").join("index.html"));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join("desktop").join("index.html"));
            cands.push(
                dir.join("..")
                    .join("Resources")
                    .join("desktop")
                    .join("index.html"),
            );
        }
    }
    cands.push(PathBuf::from("desktop/index.html"));
    let path = cands.into_iter().find(|p| p.exists());
    match path {
        Some(p) => match tokio::fs::read(&p).await {
            Ok(bytes) => {
                cors(res);
                res.headers_mut().insert(
                    "content-type",
                    HeaderValue::from_static("text/html; charset=utf-8"),
                );
                res.headers_mut()
                    .insert("cache-control", HeaderValue::from_static("no-store"));
                res.render(Bytes::from(bytes));
            }
            Err(e) => json_resp(
                res,
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"ok": false, "error": e.to_string()}),
            ),
        },
        None => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "desktop UI not found"}),
        ),
    }
}

/// Standalone music player page (`/music`), served next to the phone UI.
#[handler]
async fn music_page_handler(depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let dir = st
        .index_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    match tokio::fs::read(dir.join("music.html")).await {
        Ok(bytes) => {
            cors(res);
            res.headers_mut().insert(
                "content-type",
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            res.headers_mut()
                .insert("cache-control", HeaderValue::from_static("no-store"));
            res.render(Bytes::from(bytes));
        }
        Err(_) => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "music UI not found"}),
        ),
    }
}

#[handler]
async fn static_asset_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let name = req.uri().path().trim_start_matches('/').to_string();
    let allowed = [
        "favicon.svg",
        "icon-192.png",
        "icon-512.png",
        "apple-touch-icon.png",
        "photo-editor.js",
        "manifest.webmanifest",
        "sw.js",
    ];
    if !allowed.contains(&name.as_str()) {
        return json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        );
    }
    let st = state(depot);
    let dir = st.index_path.parent().unwrap_or(std::path::Path::new("."));
    match tokio::fs::read(dir.join(&name)).await {
        Ok(bytes) => {
            let ct = if name.ends_with(".svg") {
                "image/svg+xml"
            } else if name.ends_with(".js") {
                "application/javascript; charset=utf-8"
            } else if name.ends_with(".webmanifest") {
                "application/manifest+json; charset=utf-8"
            } else {
                "image/png"
            };
            res.headers_mut()
                .insert("content-type", HeaderValue::from_static(ct));
            if name == "sw.js" {
                res.headers_mut()
                    .insert("service-worker-allowed", HeaderValue::from_static("/"));
            }
            if name.ends_with(".js") || name.ends_with(".webmanifest") {
                res.headers_mut()
                    .insert("cache-control", HeaderValue::from_static("no-cache"));
            } else {
                res.headers_mut().insert(
                    "cache-control",
                    HeaderValue::from_static("public, max-age=86400"),
                );
            }
            res.render(Bytes::from(bytes));
        }
        Err(_) => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        ),
    }
}

async fn auth_fields(req: &mut Request) -> (String, String) {
    let body = req.payload().await.cloned().unwrap_or_default();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let user = v
        .get("username")
        .or_else(|| v.get("device"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let password = v
        .get("password")
        .or_else(|| v.get("pin"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    (user, password)
}

#[handler]
async fn login_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let ip = client_ip(req);
    if let Err(secs) = login_locked(&ip) {
        res.headers_mut().insert(
            "retry-after",
            HeaderValue::from_str(&secs.to_string()).unwrap_or(HeaderValue::from_static("30")),
        );
        return json_resp(
            res,
            StatusCode::TOO_MANY_REQUESTS,
            json!({"ok": false, "error": "rate_limited", "message": format!("Too many attempts. Try again in {} s.", secs)}),
        );
    }
    let (user, password) = auth_fields(req).await;
    let st = state(depot);
    match st.store().login(&user, &password) {
        Ok(l) => {
            login_ok(&ip);
            set_session_cookie(req, res, &l.token);
            json_resp(
                res,
                StatusCode::OK,
                json!({"ok": true, "username": user, "slug": l.slug, "created": false, "token": l.token, "folder": st.store().files_dir(&l.slug).to_string_lossy()}),
            )
        }
        Err(_) => {
            login_failed(&ip);
            json_resp(
                res,
                StatusCode::UNAUTHORIZED,
                json!({"ok": false, "error": "credentials", "message": "Wrong username or password."}),
            )
        }
    }
}

#[handler]
async fn register_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let ip = client_ip(req);
    if let Err(secs) = login_locked(&ip) {
        res.headers_mut().insert(
            "retry-after",
            HeaderValue::from_str(&secs.to_string()).unwrap_or(HeaderValue::from_static("30")),
        );
        return json_resp(
            res,
            StatusCode::TOO_MANY_REQUESTS,
            json!({"ok": false, "error": "rate_limited", "message": format!("Too many attempts. Try again in {} s.", secs)}),
        );
    }
    login_failed(&ip);
    let (user, password) = auth_fields(req).await;
    let st = state(depot);
    match st.store().register(&user, &password) {
        Ok(l) => {
            set_session_cookie(req, res, &l.token);
            json_resp(
                res,
                StatusCode::OK,
                json!({"ok": true, "username": user, "slug": l.slug, "created": true, "token": l.token, "folder": st.store().files_dir(&l.slug).to_string_lossy()}),
            )
        }
        Err(LoginError::AlreadyExists) => json_resp(
            res,
            StatusCode::CONFLICT,
            json!({"ok": false, "error": "exists", "message": "That username is already taken. Log in instead."}),
        ),
        Err(_) => json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "invalid", "message": "Enter a username (max 40 chars) and a password of at least 4 characters."}),
        ),
    }
}

/// Set the HttpOnly session cookie (Secure only when the request came over HTTPS).
fn set_session_cookie(req: &Request, res: &mut Response, token: &str) {
    let secure = if req.scheme() == &http::uri::Scheme::HTTPS {
        "; Secure"
    } else {
        ""
    };
    let v = format!(
        "ps_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
        30 * 86400
    );
    if let Ok(hv) = HeaderValue::from_str(&v) {
        res.headers_mut().insert("set-cookie", hv);
    }
}

/// Current session's account (used by the phone UI to resume from a saved token).
#[handler]
async fn me_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    match auth_slug(req, depot) {
        Some(slug) => {
            let name = st
                .store()
                .devices_snapshot()
                .into_iter()
                .find(|r| r.slug == slug)
                .map(|r| r.slug.clone())
                .unwrap_or_else(|| slug.clone());
            json_resp(
                res,
                StatusCode::OK,
                json!({"ok": true, "slug": slug, "username": name, "folder": st.store().files_dir(&slug).to_string_lossy()}),
            )
        }
        None => json_resp(
            res,
            StatusCode::UNAUTHORIZED,
            json!({"ok": false, "error": "login required"}),
        ),
    }
}

/// Drop the caller's session (bearer token and cookie) and clear the cookie.
#[handler]
async fn logout_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let t = bearer_token(req);
    let removed = state(depot).store().revoke_token(&t);
    res.headers_mut().insert(
        "set-cookie",
        HeaderValue::from_static("ps_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"),
    );
    json_resp(res, StatusCode::OK, json!({"ok": true, "revoked": removed}))
}

/// Refuse writes when the destination disk has less than 64 MB free.
fn disk_guard(st: &AppState) -> Result<(), String> {
    if let Some(free) = disk_free_bytes(st.store().dest()) {
        if free < 64 * 1024 * 1024 {
            return Err(format!("disk full: only {} MB free", free / (1024 * 1024)));
        }
    }
    Ok(())
}

/// Enforce optional storage caps: total quota and per-account quota (0 = unlimited).
fn quota_guard(st: &AppState, slug: &str, incoming: u64) -> Result<(), String> {
    let total_cap = st.store().quota_bytes();
    if total_cap > 0 && st.store().total_bytes() + incoming > total_cap {
        return Err("storage quota reached for this computer".into());
    }
    let acc_cap = st.store().account_quota_bytes();
    if acc_cap > 0 && st.store().account_bytes(slug) + incoming > acc_cap {
        return Err("storage quota reached for this account".into());
    }
    Ok(())
}

#[handler]
async fn upload_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    if let Err(e) = disk_guard(st) {
        return json_resp(
            res,
            StatusCode::INSUFFICIENT_STORAGE,
            json!({"ok": false, "error": e}),
        );
    }
    let slug = match device_from(req, depot) {
        Ok((s, _)) => s,
        Err(e) => return auth_err(res, e),
    };
    let store = st.store();
    let make_tmp = move || store.temp_path();
    // 2 GB per upload (resumable chunked uploads are the path for larger files).
    let parsed = match crate::multipart::parse_streaming(req, make_tmp, MAX_UPLOAD_BYTES).await {
        Ok(p) => p,
        Err(e) => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": e.to_string()}),
            )
        }
    };
    let file = match parsed.file {
        Some(f) => f,
        None => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": "no file part"}),
            )
        }
    };
    if let Err(e) = quota_guard(st, &slug, file.size) {
        let _ = std::fs::remove_file(&file.tmp_path);
        return json_resp(
            res,
            StatusCode::INSUFFICIENT_STORAGE,
            json!({"ok": false, "error": e}),
        );
    }
    let category = parsed
        .fields
        .get("category")
        .cloned()
        .unwrap_or_else(|| "file".into());
    let source = parsed
        .fields
        .get("source")
        .cloned()
        .unwrap_or_else(|| "unknown".into());
    let declared_hash = parsed.fields.get("hash").cloned().unwrap_or_default();
    if !declared_hash.is_empty() && !declared_hash.eq_ignore_ascii_case(&file.sha256) {
        let _ = std::fs::remove_file(&file.tmp_path);
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "hash mismatch"}),
        );
    }
    match st.store().record(
        &slug,
        &file.tmp_path,
        file.sha256.clone(),
        &file.filename,
        &category,
        &source,
        file.size as i64,
        &file.content_type,
    ) {
        Ok(r) => {
            notify_indexed(st, &slug, &r);
            json_resp(
                res,
                StatusCode::OK,
                json!({
                    "ok": true, "hash": r.hash, "name": file.filename, "size": file.size,
                    "duplicate": r.duplicate, "stored_as": r.stored_as, "category": category, "source": source,
                }),
            )
        }
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

fn page_params(req: &Request) -> (usize, usize) {
    // Returns (offset, limit); limit 0 = everything.
    let q = req.uri().query().unwrap_or("");
    let get = |k: &str| {
        q.split('&')
            .find_map(|kv| kv.strip_prefix(&format!("{}=", k)))
            .and_then(|v| v.parse::<usize>().ok())
    };
    (get("offset").unwrap_or(0), get("limit").unwrap_or(0))
}

/// Attach `taken_at` / `duration_sec` (probed EXIF / video duration) to a file item.
fn attach_media_meta(store: &Store, item: &mut Value, hash: &str) {
    if let Some(m) = store.media_meta(hash) {
        if let Some(t) = &m.taken_at {
            item["taken_at"] = json!(t);
        }
        if let Some(d) = m.duration_sec {
            item["duration_sec"] = json!(d);
        }
    }
}

#[handler]
async fn files_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    // ?all=1 lists every account's files (for the "all users" view in the phone UI).
    let want_all = req
        .uri()
        .query()
        .map(|q| q.split('&').any(|kv| kv == "all=1"))
        .unwrap_or(false);
    if want_all {
        // Fully shared family library: any logged-in user can browse every
        // account's files (the desktop loopback needs no token).
        if !is_loopback(req) && auth_slug(req, depot).is_none() {
            return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
        }
        let st = state(depot);
        let mut items: Vec<Value> = Vec::new();
        for rec in st.store().devices_snapshot() {
            for e in st.store().list(&rec.slug) {
                let mut item = json!({
                    "name": e.name, "hash": e.hash, "category": e.category, "source": e.source,
                    "size": e.size, "mime": e.mime, "received": e.received, "stored_as": e.stored_as,
                    "device": rec.slug,
                });
                attach_media_meta(st.store(), &mut item, &e.hash);
                if let Some(se) = &st.search {
                    if let Some((key, label)) = se.geo_key_label(&e.hash) {
                        item["place"] = json!({"key": key, "label": label});
                    }
                }
                items.push(item);
            }
        }
        items.sort_by(|a, b| b["received"].as_str().cmp(&a["received"].as_str()));
        let all_count = items.len();
        let total: i64 = items.iter().map(|i| i["size"].as_i64().unwrap_or(0)).sum();
        let (offset, limit) = page_params(req);
        let page: Vec<Value> = if limit > 0 {
            items.into_iter().skip(offset).take(limit).collect()
        } else {
            items
        };
        return json_resp(
            res,
            StatusCode::OK,
            json!({"ok": true, "count": all_count, "returned": page.len(), "offset": offset, "limit": limit, "total_bytes": total, "items": page, "all": true}),
        );
    }
    match device_from(req, depot) {
        Ok((slug, store)) => {
            let (offset, limit) = page_params(req);
            let (entries, count, total) = store.list_page(&slug, offset, limit);
            let search = state(depot).search.clone();
            let items: Vec<Value> = entries.into_iter().map(|e| {
                let mut item = json!({
                    "name": e.name, "hash": e.hash, "category": e.category, "source": e.source,
                    "size": e.size, "mime": e.mime, "received": e.received, "stored_as": e.stored_as,
                    "device": slug,
                });
                attach_media_meta(store, &mut item, &e.hash);
                if let Some(se) = &search {
                    if let Some((key, label)) = se.geo_key_label(&e.hash) {
                        item["place"] = json!({"key": key, "label": label});
                    }
                }
                item
            }).collect();
            json_resp(
                res,
                StatusCode::OK,
                json!({"ok": true, "count": count, "returned": items.len(), "offset": offset, "limit": limit, "total_bytes": total, "items": items}),
            )
        }
        Err(e) => auth_err(res, e),
    }
}

#[handler]
async fn received_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    match device_from(req, depot) {
        Ok((slug, store)) => json_resp(
            res,
            StatusCode::OK,
            json!({"ok": true, "hashes": store.existing_hashes(&slug)}),
        ),
        Err(e) => auth_err(res, e),
    }
}

#[handler]
async fn download_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    // Salvo already percent-decodes path params; decoding again corrupts `%` names.
    let name = req.param::<String>("name").unwrap_or_default();
    let safe = match crate::store::safe_filename(&name) {
        Some(s) => s,
        None => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": "bad name"}),
            )
        }
    };
    // Fully shared library: reading any account's file allowed when logged in.
    let (slug, store) = match readable_account(req, depot) {
        Ok(x) => x,
        Err(e) => return auth_err(res, e),
    };
    let target = store.files_dir(&slug).join(&safe);
    let real = match std::fs::canonicalize(&target) {
        Ok(p) => p,
        Err(_) => {
            return json_resp(
                res,
                StatusCode::NOT_FOUND,
                json!({"ok": false, "error": "not found"}),
            )
        }
    };
    let base = std::fs::canonicalize(store.files_dir(&slug)).unwrap_or_default();
    if !real.starts_with(&base) {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "bad name"}),
        );
    }
    let inline = req
        .uri()
        .query()
        .map(|q| q.split('&').any(|kv| kv == "inline=1"))
        .unwrap_or(false);
    let mime = mime_for_name(&safe);
    let ascii = safe.replace('"', "_");
    let quoted: String = {
        let mut q = String::new();
        for b in ascii.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                q.push(b as char);
            } else {
                q.push_str(&format!("%{:02X}", b));
            }
        }
        q
    };
    let disp = if inline { "inline" } else { "attachment" };
    let disp_val = HeaderValue::from_str(&format!(
        "{}; filename=\"{}\"; filename*=UTF-8''{}",
        disp, ascii, quoted
    ))
    .ok();

    let mut nf = match salvo::fs::NamedFile::builder(&real).build().await {
        Ok(n) => n,
        Err(_) => {
            return json_resp(
                res,
                StatusCode::NOT_FOUND,
                json!({"ok": false, "error": "not found"}),
            )
        }
    };
    if let Ok(ct) = mime.parse::<salvo::http::mime::Mime>() {
        nf.set_content_type(ct);
    }
    if let Some(d) = disp_val {
        nf.set_content_disposition(d);
    }
    nf.send(req.headers(), res).await;
}

/// GET /api/thumb/{name}?device=<slug>&w=<160|320|512> — cached JPEG thumbnail
/// (max `w` on the long side) of an image in the library.
#[handler]
async fn thumb_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let name = req.param::<String>("name").unwrap_or_default();
    let Some(safe) = crate::store::safe_filename(&name) else {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "bad name"}),
        );
    };
    let (slug, store) = match readable_account(req, depot) {
        Ok(x) => x,
        Err(e) => return auth_err(res, e),
    };
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let w = crate::thumbs::width_of(q.get("w").and_then(|v| v.parse::<u32>().ok()));
    // Images and videos get thumbnails (videos: a frame); other kinds are 404
    // (the UI falls back to an icon).
    let entry = store.list(&slug).into_iter().find(|e| {
        e.stored_as == safe
            && (e.mime.starts_with("image/")
                || e.mime.starts_with("video/")
                || crate::media::is_image_ext_name(&e.name)
                || crate::media::is_video_ext(&e.name))
    });
    let Some(entry) = entry else {
        return json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        );
    };
    let original = store.files_dir(&slug).join(&safe);
    let original_for_render = original.clone();
    let dest = store.dest().to_path_buf();
    let hash = entry.hash.clone();
    let mime = entry.mime.clone();
    let rendered = tokio::task::spawn_blocking(move || {
        crate::thumbs::cached(&dest, &hash, w, &original_for_render)
    })
    .await;
    match rendered {
        Ok(Ok((path, _fresh))) => match tokio::fs::read(&path).await {
            Ok(bytes) => {
                cors(res);
                res.headers_mut()
                    .insert("content-type", HeaderValue::from_static("image/jpeg"));
                res.headers_mut().insert(
                    "cache-control",
                    HeaderValue::from_static("private, max-age=86400"),
                );
                res.render(Bytes::from(bytes));
            }
            Err(_) => json_resp(
                res,
                StatusCode::NOT_FOUND,
                json!({"ok": false, "error": "no thumbnail"}),
            ),
        },
        // Not decodable by the image crate (HEIC etc.): let the browser try the
        // original inline instead of showing a broken card.
        Ok(Err(_)) | Err(_) => {
            let mut nf = match salvo::fs::NamedFile::builder(&original).build().await {
                Ok(n) => n,
                Err(_) => {
                    return json_resp(
                        res,
                        StatusCode::NOT_FOUND,
                        json!({"ok": false, "error": "not found"}),
                    )
                }
            };
            if let Ok(ct) = mime.parse::<salvo::http::mime::Mime>() {
                nf.set_content_type(ct);
            }
            if let Ok(d) = HeaderValue::from_str("inline; filename=\"thumb\"") {
                nf.set_content_disposition(d);
            }
            nf.send(req.headers(), res).await;
        }
    }
}

fn mime_for_name(name: &str) -> &'static str {
    let e = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match e.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "3gp" => "video/3gpp",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "pdf" => "application/pdf",
        "txt" | "log" | "md" | "csv" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "html" | "htm" => "text/html; charset=utf-8",
        "xml" => "application/xml",
        _ => "application/octet-stream",
    }
}

fn is_loopback(req: &Request) -> bool {
    req.remote_addr()
        .ip()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Queue a newly stored file for background indexing (no-op for duplicates).
fn notify_indexed(st: &AppState, slug: &str, r: &crate::store::RecordResult) {
    if !r.duplicate {
        if let Some(e) = &st.search {
            e.enqueue(slug, &r.stored_as, &r.hash);
        }
        if let Some(e) = &st.reels {
            e.notify_uploaded();
        }
    }
}

#[handler]
async fn duplicates_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let groups = if auth_slug(req, depot).is_some() || is_loopback(req) {
        st.store().duplicates()
    } else {
        return json_resp(
            res,
            StatusCode::UNAUTHORIZED,
            json!({"ok": false, "error": "login required"}),
        );
    };
    let total: usize = groups
        .iter()
        .map(|g| g["count"].as_u64().unwrap_or(1) as usize - 1)
        .sum();
    json_resp(
        res,
        StatusCode::OK,
        json!({"ok": true, "groups": groups, "total_duplicates": total}),
    );
}

#[handler]
async fn accounts_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    json_resp(
        res,
        StatusCode::OK,
        json!({"ok": true, "accounts": st.store().accounts()}),
    );
}

#[handler]
async fn server_info_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    json_resp(
        res,
        StatusCode::OK,
        json!({
            "ok": true, "dest": st.store().dest().to_string_lossy(),
            "files_root": st.store().dest().join("devices").to_string_lossy(),
            "accounts": st.store().accounts(),
        }),
    );
}

#[handler]
async fn qr_handler(req: &mut Request, _depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let q = urllib::parse_query(req.uri().query().unwrap_or(""));
    let data = q.get("data").cloned().unwrap_or_default();
    if data.is_empty() {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "data required"}),
        );
    }
    let code =
        match qrcode::QrCode::with_error_correction_level(data.as_bytes(), qrcode::EcLevel::M) {
            Ok(c) => c,
            Err(_) => {
                return json_resp(
                    res,
                    StatusCode::BAD_REQUEST,
                    json!({"ok": false, "error": "too long for QR"}),
                )
            }
        };
    let colors = code.to_colors();
    let n = code.width();
    let quiet = 4usize;
    let total = n + quiet * 2;
    let mut svg = String::with_capacity(total * total * 10);
    svg.push_str(&format!("<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 {t} {t}' shape-rendering='crispEdges'><rect width='{t}' height='{t}' fill='#ffffff'/><path fill='#141b2d' d='", t = total));
    for y in 0..n {
        for x in 0..n {
            if colors[y * n + x] == qrcode::Color::Dark {
                svg.push_str(&format!("M{},{}h1v1h-1z", x + quiet, y + quiet));
            }
        }
    }
    svg.push_str("'/></svg>");
    cors(res);
    res.headers_mut()
        .insert("content-type", HeaderValue::from_static("image/svg+xml"));
    res.render(svg);
}

mod urllib {
    use std::collections::HashMap;
    pub fn parse_query(q: &str) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for kv in q.split('&') {
            if let Some((k, v)) = kv.split_once('=') {
                out.insert(decode(k), decode(v));
            }
        }
        out
    }
    fn decode(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            if b[i] == b'+' {
                out.push(b' ');
            } else {
                out.push(b[i]);
            }
            i += 1;
        }
        String::from_utf8_lossy(&out).to_string()
    }
}

#[handler]
async fn admin_files_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    let mut items: Vec<Value> = Vec::new();
    {
        let devices = st.store().devices_snapshot();
        for rec in devices {
            for e in st.store().list(&rec.slug) {
                let mut item = json!({
                    "device": rec.slug, "name": e.name, "hash": e.hash, "category": e.category,
                    "source": e.source, "size": e.size, "mime": e.mime, "received": e.received,
                    "stored_as": e.stored_as,
                });
                attach_media_meta(st.store(), &mut item, &e.hash);
                if let Some(se) = &st.search {
                    if let Some((key, label)) = se.geo_key_label(&e.hash) {
                        item["place"] = json!({"key": key, "label": label});
                    }
                }
                items.push(item);
            }
        }
    }
    items.sort_by(|a, b| b["received"].as_str().cmp(&a["received"].as_str()));
    let all_count = items.len();
    let total: i64 = items.iter().map(|i| i["size"].as_i64().unwrap_or(0)).sum();
    let (offset, limit) = page_params(req);
    let page: Vec<Value> = if limit > 0 {
        items.into_iter().skip(offset).take(limit).collect()
    } else {
        items
    };
    json_resp(
        res,
        StatusCode::OK,
        json!({"ok": true, "count": all_count, "returned": page.len(), "offset": offset, "limit": limit, "total_bytes": total, "items": page}),
    );
}

#[handler]
async fn admin_import_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    let store = st.store();
    let make_tmp = move || store.temp_path();
    let parsed = match crate::multipart::parse_streaming(req, make_tmp, MAX_UPLOAD_BYTES).await {
        Ok(p) => p,
        Err(e) => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": e.to_string()}),
            )
        }
    };
    let device = parsed.fields.get("device").cloned().unwrap_or_default();
    let slug = match st.store().slug_for_device(&device) {
        Some(s) => s,
        None => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": "unknown account"}),
            )
        }
    };
    let Some(file) = parsed.file else {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "no file part"}),
        );
    };
    let name = file.filename.clone();
    let mime = mime_for_name(&name);
    match st.store().record(
        &slug,
        &file.tmp_path,
        file.sha256.clone(),
        &name,
        "imported",
        "desktop",
        file.size as i64,
        mime,
    ) {
        Ok(r) => {
            notify_indexed(st, &slug, &r);
            json_resp(
                res,
                StatusCode::OK,
                json!({"ok": true, "hash": r.hash, "duplicate": r.duplicate, "stored_as": r.stored_as, "size": file.size}),
            )
        }
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

#[handler]
async fn admin_save_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let body = req
        .payload_with_max_size(64 * 1024 * 1024)
        .await
        .cloned()
        .unwrap_or_default();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let device = v.get("device").and_then(|x| x.as_str()).unwrap_or("");
    let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("");
    let mime = v
        .get("mime")
        .and_then(|x| x.as_str())
        .unwrap_or("application/octet-stream");
    let category = v
        .get("category")
        .and_then(|x| x.as_str())
        .unwrap_or("edited");
    let data_b64 = v.get("data_base64").and_then(|x| x.as_str()).unwrap_or("");
    let st = state(depot);
    let slug = match st.store().slug_for_device(device) {
        Some(s) => s,
        None => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": "unknown account"}),
            )
        }
    };
    let data = match base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        data_b64.as_bytes(),
    ) {
        Ok(d) => d,
        Err(_) => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": "bad base64"}),
            )
        }
    };
    let tmp = st.store().temp_path();
    if std::fs::write(&tmp, &data).is_err() {
        return json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": "write failed"}),
        );
    }
    let hash = crate::store::sha256_hex(&data);
    match st.store().record(
        &slug,
        &tmp,
        hash.clone(),
        name,
        category,
        "desktop-edit",
        data.len() as i64,
        mime,
    ) {
        Ok(r) => {
            notify_indexed(st, &slug, &r);
            json_resp(
                res,
                StatusCode::OK,
                json!({"ok": true, "hash": r.hash, "duplicate": r.duplicate, "stored_as": r.stored_as, "size": data.len()}),
            )
        }
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

#[handler]
async fn bin_preview_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let id = req.param::<String>("id").unwrap_or_default();
    if let Err(e) = bin_allowed(req, depot, &id) {
        return auth_err(res, e);
    }
    let st = state(depot);
    let Some((path, stored)) = st.store().bin_file(&id) else {
        return json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        );
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            cors(res);
            res.headers_mut().insert(
                "content-type",
                HeaderValue::from_static(mime_for_name(&stored)),
            );
            res.headers_mut()
                .insert("content-disposition", HeaderValue::from_static("inline"));
            res.render(Bytes::from(bytes));
        }
        Err(_) => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        ),
    }
}

#[handler]
async fn bin_list_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let items = if auth_slug(req, depot).is_some() || is_loopback(req) {
        // Fully shared library: everyone sees the whole bin; optional ?device= filter.
        let dev = q_or_header(req, "device", "x-device");
        let slug = if dev.is_empty() {
            None
        } else {
            st.store().slug_for_device(&dev)
        };
        st.store().bin_list(slug.as_deref())
    } else {
        return json_resp(
            res,
            StatusCode::UNAUTHORIZED,
            json!({"ok": false, "error": "login required"}),
        );
    };
    json_resp(
        res,
        StatusCode::OK,
        json!({"ok": true, "items": items, "count": items.len(), "retention_days": 30}),
    );
}

#[handler]
async fn bin_restore_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let id = req.param::<String>("id").unwrap_or_default();
    if let Err(e) = bin_allowed(req, depot, &id) {
        return auth_err(res, e);
    }
    let st = state(depot);
    match st.store().restore_bin_entry(&id) {
        Some((slug, hash, stored_as)) => {
            if let Some(e) = &st.search {
                e.enqueue(&slug, &stored_as, &hash);
            }
            if let Some(e) = &st.reels {
                e.notify_uploaded();
            }
            json_resp(res, StatusCode::OK, json!({"ok": true, "device": slug}))
        }
        None => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found in bin"}),
        ),
    }
}

#[handler]
async fn bin_purge_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let id = req.param::<String>("id").unwrap_or_default();
    if let Err(e) = bin_allowed(req, depot, &id) {
        return auth_err(res, e);
    }
    let st = state(depot);
    match st.store().purge_bin(&id) {
        Some(hash) => {
            crate::thumbs::remove_for_hash(st.store().dest(), &hash);
            st.store().remove_media_meta(std::slice::from_ref(&hash));
            if let Some(e) = &st.search {
                e.forget(&hash);
            }
            json_resp(res, StatusCode::OK, json!({"ok": true}))
        }
        None => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found in bin"}),
        ),
    }
}

#[handler]
async fn bin_bulk_delete_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    // Fully shared library: any logged-in user may move files of any account to Bin.
    let slug = match readable_account(req, depot) {
        Ok((s, _)) => s,
        Err(e) => return auth_err(res, e),
    };
    let body = req
        .payload_with_max_size(1024 * 1024)
        .await
        .cloned()
        .unwrap_or_default();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let names: Vec<String> = v["names"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let st = state(depot);
    let mut moved = Vec::new();
    let mut failed = Vec::new();
    for n in names {
        if let Some(hash) = st.store().delete_file(&slug, &n) {
            crate::thumbs::remove_for_hash(st.store().dest(), &hash);
            if let Some(e) = &st.search {
                e.forget(&hash);
            }
            moved.push(n);
        } else {
            failed.push(n);
        }
    }
    json_resp(
        res,
        StatusCode::OK,
        json!({"ok": true, "moved": moved, "failed": failed}),
    )
}

#[handler]
async fn delete_file_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let name = req.param::<String>("name").unwrap_or_default();
    // Fully shared library: any logged-in user may delete any account's file.
    let (slug, _store) = match readable_account(req, depot) {
        Ok(x) => x,
        Err(e) => return auth_err(res, e),
    };
    let st = state(depot);
    match st.store().delete_file(&slug, &name) {
        Some(hash) => {
            crate::thumbs::remove_for_hash(st.store().dest(), &hash);
            if let Some(e) = &st.search {
                e.forget(&hash);
            }
            json_resp(res, StatusCode::OK, json!({"ok": true}))
        }
        None => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        ),
    }
}

// ---------- gRPC / gRPC-Web ----------

fn grpc_message_ok(proto_msg: &impl prost::Message) -> Bytes {
    let payload = proto_msg.encode_to_vec();
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0u8);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    Bytes::from(out)
}

fn decode_grpc_request(req_body: &[u8]) -> Result<Bytes, String> {
    if req_body.len() < 5 {
        return Err("grpc frame too short".into());
    }
    let flag = req_body[0];
    if flag != 0 {
        return Err("compressed frames unsupported".into());
    }
    let len = u32::from_be_bytes([req_body[1], req_body[2], req_body[3], req_body[4]]) as usize;
    if req_body.len() < 5 + len {
        return Err("truncated grpc frame".into());
    }
    Ok(Bytes::copy_from_slice(&req_body[5..5 + len]))
}

fn is_grpc_web(req: &Request) -> bool {
    req.headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|ct| ct.contains("grpc-web"))
        .unwrap_or(false)
}

/// Reply with one gRPC/gRPC-Web unary message.
fn grpc_reply(req: &Request, res: &mut Response, msg: Bytes, status: u32, message: &str) {
    cors(res);
    let ver = match req.version() {
        salvo::http::Version::HTTP_3 => "h3",
        salvo::http::Version::HTTP_2 => "h2",
        _ => "http/1.1",
    };
    if let Ok(v) = HeaderValue::from_str(ver) {
        res.headers_mut().insert("x-http-version", v);
    }
    let web = is_grpc_web(req);
    let ct = if web {
        "application/grpc-web+proto"
    } else {
        "application/grpc"
    };
    res.status_code(StatusCode::OK);
    res.headers_mut()
        .insert("content-type", HeaderValue::from_static(ct));
    let sha = HeaderValue::from_static("same-origin");
    res.headers_mut()
        .insert("grpc-accept-encoding", HeaderValue::from_static("identity"));
    let _ = sha;
    let mut trailers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&status.to_string()) {
        trailers.insert("grpc-status", v);
    }
    if status != 0 {
        let enc = percent_encode(message);
        if let Ok(v) = HeaderValue::from_str(&enc) {
            trailers.insert("grpc-message", v);
        }
    }
    if web {
        // gRPC-Web over HTTP/1.1: trailer frame in the body with MSB set.
        let mut tdata = String::new();
        for (k, v) in trailers.iter() {
            if let Ok(vs) = v.to_str() {
                tdata.push_str(k.as_str());
                tdata.push_str(": ");
                tdata.push_str(vs);
                tdata.push_str("\r\n");
            }
        }
        let mut body = Vec::with_capacity(msg.len() + 5 + tdata.len());
        body.extend_from_slice(&msg);
        body.push(0x80);
        body.extend_from_slice(&(tdata.len() as u32).to_be_bytes());
        body.extend_from_slice(tdata.as_bytes());
        res.render(Bytes::from(body));
    } else {
        // Native gRPC over HTTP/2 or HTTP/3: real trailers via channel body.
        let mut tx = res.channel();
        tokio::spawn(async move {
            let _ = tx.send_data(msg).await;
            let _ = tx.send_trailers(trailers).await;
        });
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

async fn read_grpc_request(req: &mut Request) -> Result<Bytes, String> {
    let ct = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let web_text = ct.contains("grpc-web-text");
    let payload = req
        .payload_with_max_size(64 * 1024 * 1024)
        .await
        .map_err(|e| format!("read body: {}", e))?
        .clone();
    let bytes = if web_text {
        // base64 (possibly not for unary text mode? gRPC-Web text uses base64)
        base64_decode(&payload)?
    } else {
        payload.to_vec()
    };
    decode_grpc_request(&bytes)
}

fn base64_decode(input: &[u8]) -> Result<Vec<u8>, String> {
    let s: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let val = |c: u8| -> Result<u8, String> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' | b'-' => Ok(62),
            b'/' | b'_' => Ok(63),
            _ => Err("bad base64".to_string()),
        }
    };
    let mut i = 0;
    while i + 4 <= s.len() {
        let a = val(s[i])?;
        let b = val(s[i + 1])?;
        let c = if s[i + 2] == b'=' { 0 } else { val(s[i + 2])? };
        let d = if s[i + 3] == b'=' { 0 } else { val(s[i + 3])? };
        out.push((a << 2) | (b >> 4));
        if s[i + 2] != b'=' {
            out.push((b << 4) | (c >> 2));
        }
        if s[i + 3] != b'=' {
            out.push((c << 6) | d);
        }
        i += 4;
    }
    Ok(out)
}

#[handler]
async fn grpc_upload_chunk(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    // Allow device via X-Device header or proto field.
    let header_device = req
        .headers()
        .get("x-device")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = match read_grpc_request(req).await {
        Ok(b) => b,
        Err(e) => {
            let reply = pfs::UploadChunkReply {
                ok: false,
                error: e.clone(),
                ..Default::default()
            };
            return grpc_reply(req, res, grpc_message_ok(&reply), 3, &e);
        }
    };
    let msg = match prost::Message::decode(body.as_ref()) {
        Ok(m) => m,
        Err(e) => {
            let reply = pfs::UploadChunkReply {
                ok: false,
                error: format!("decode: {}", e),
                ..Default::default()
            };
            return grpc_reply(req, res, grpc_message_ok(&reply), 3, "decode error");
        }
    };
    let msg: pfs::UploadChunkRequest = msg;
    let device = if !msg.device.is_empty() {
        msg.device.clone()
    } else {
        urlencoding_decode(&header_device)
    };
    let slug = match grpc_account(req, depot, &device) {
        Ok(s) => s,
        Err(e) => {
            let reply = pfs::UploadChunkReply {
                ok: false,
                error: e.into(),
                ..Default::default()
            };
            return grpc_reply(req, res, grpc_message_ok(&reply), 16, e);
        }
    };
    if let Err(e) = disk_guard(st) {
        let reply = pfs::UploadChunkReply {
            ok: false,
            error: e,
            ..Default::default()
        };
        return grpc_reply(req, res, grpc_message_ok(&reply), 13, "disk full");
    }
    if msg.r#final {
        let incoming = if msg.size > 0 {
            msg.size as u64
        } else {
            msg.data.len() as u64
        };
        if let Err(e) = quota_guard(st, &slug, incoming) {
            let reply = pfs::UploadChunkReply {
                ok: false,
                error: e,
                ..Default::default()
            };
            return grpc_reply(req, res, grpc_message_ok(&reply), 8, "quota exceeded");
        }
    }
    let declared_size = if msg.size > 0 {
        Some(msg.size as u64)
    } else {
        None
    };
    let declared_hash = if msg.sha256.is_empty() {
        None
    } else {
        Some(msg.sha256.as_str())
    };
    let outcome = st.store().upload_chunk(
        &slug,
        &msg.upload_id,
        msg.offset.max(0) as u64,
        &msg.data,
        msg.r#final,
        &msg.name,
        &msg.category,
        &msg.source,
        &msg.mime,
        declared_size,
        declared_hash,
    );
    match outcome {
        Ok(ChunkOutcome::Appended { received }) => {
            let reply = pfs::UploadChunkReply {
                ok: true,
                received: received as i64,
                ..Default::default()
            };
            grpc_reply(req, res, grpc_message_ok(&reply), 0, "");
        }
        Ok(ChunkOutcome::AlreadyHas { received }) => {
            let reply = pfs::UploadChunkReply {
                ok: true,
                received: received as i64,
                ..Default::default()
            };
            grpc_reply(req, res, grpc_message_ok(&reply), 0, "");
        }
        Ok(ChunkOutcome::OffsetAhead { received }) => {
            let reply = pfs::UploadChunkReply {
                ok: false,
                received: received as i64,
                error: "offset ahead; rewind".into(),
                ..Default::default()
            };
            grpc_reply(req, res, grpc_message_ok(&reply), 9, "offset ahead");
        }
        Ok(ChunkOutcome::Finished {
            duplicate,
            stored_as,
            hash,
            received,
        }) => {
            if !duplicate {
                if let Some(e) = &st.search {
                    e.enqueue(&slug, &stored_as, &hash);
                }
                if let Some(e) = &st.reels {
                    e.notify_uploaded();
                }
            }
            let reply = pfs::UploadChunkReply {
                ok: true,
                done: true,
                duplicate,
                stored_as,
                hash,
                received: received as i64,
                error: String::new(),
            };
            grpc_reply(req, res, grpc_message_ok(&reply), 0, "");
        }
        Ok(ChunkOutcome::NoSession) => {
            let reply = pfs::UploadChunkReply {
                ok: false,
                error: "no session".into(),
                ..Default::default()
            };
            grpc_reply(req, res, grpc_message_ok(&reply), 9, "no session");
        }
        Err(e) => {
            let reply = pfs::UploadChunkReply {
                ok: false,
                error: e.to_string(),
                ..Default::default()
            };
            let code = if e.kind() == std::io::ErrorKind::InvalidData {
                3
            } else {
                13
            };
            grpc_reply(req, res, grpc_message_ok(&reply), code, &e.to_string());
        }
    }
}

#[handler]
async fn grpc_cancel_upload(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let body = match read_grpc_request(req).await {
        Ok(b) => b,
        Err(e) => {
            let reply = pfs::CancelUploadReply { ok: false };
            return grpc_reply(req, res, grpc_message_ok(&reply), 3, &e);
        }
    };
    let msg: pfs::CancelUploadRequest = prost::Message::decode(body.as_ref()).unwrap_or_default();
    let slug = grpc_account(req, depot, &msg.device).unwrap_or_default();
    let ok = if slug.is_empty() {
        false
    } else {
        st.store().cancel_upload(&slug, &msg.upload_id)
    };
    let reply = pfs::CancelUploadReply { ok };
    grpc_reply(req, res, grpc_message_ok(&reply), 0, "");
}

#[handler]
async fn grpc_list_files(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let body = match read_grpc_request(req).await {
        Ok(b) => b,
        Err(e) => {
            let reply = pfs::ListFilesReply { files: vec![] };
            return grpc_reply(req, res, grpc_message_ok(&reply), 3, &e);
        }
    };
    let msg: pfs::ListFilesRequest = prost::Message::decode(body.as_ref()).unwrap_or_default();
    let files = grpc_account(req, depot, &msg.device)
        .ok()
        .map(|slug| {
            st.store()
                .list(&slug)
                .into_iter()
                .map(|e| pfs::FileInfo {
                    name: e.name,
                    hash: e.hash,
                    category: e.category,
                    source: e.source,
                    size: e.size,
                    mime: e.mime,
                    received: e.received,
                    stored_as: e.stored_as,
                })
                .collect()
        })
        .unwrap_or_default();
    let reply = pfs::ListFilesReply { files };
    grpc_reply(req, res, grpc_message_ok(&reply), 0, "");
}

#[handler]
async fn grpc_unknown(req: &mut Request, res: &mut Response) {
    let _ = req;
    res.status_code(StatusCode::OK);
    cors(res);
    res.headers_mut()
        .insert("content-type", HeaderValue::from_static("application/grpc"));
    let mut trailers = HeaderMap::new();
    trailers.insert("grpc-status", HeaderValue::from_static("12"));
    trailers.insert("grpc-message", HeaderValue::from_static("unimplemented"));
    let mut tx = res.channel();
    tokio::spawn(async move {
        let _ = tx.send_trailers(trailers).await;
    });
}

#[handler]
async fn quota_get_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    json_resp(
        res,
        StatusCode::OK,
        json!({
            "ok": true,
            "total_quota_bytes": st.store().quota_bytes(),
            "account_quota_bytes": st.store().account_quota_bytes(),
            "used_bytes": st.store().total_bytes(),
        }),
    );
}

#[handler]
async fn quota_set_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let body = req
        .payload_with_max_size(64 * 1024)
        .await
        .cloned()
        .unwrap_or_default();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let st = state(depot);
    if let Some(t) = v.get("total_quota_bytes").and_then(|x| x.as_u64()) {
        let _ = st.store().set_quota_bytes(t);
    }
    if let Some(a) = v.get("account_quota_bytes").and_then(|x| x.as_u64()) {
        let _ = st.store().set_account_quota_bytes(a);
    }
    json_resp(
        res,
        StatusCode::OK,
        json!({
            "ok": true,
            "total_quota_bytes": st.store().quota_bytes(),
            "account_quota_bytes": st.store().account_quota_bytes(),
        }),
    );
}

#[handler]
async fn usage_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    let accounts: Vec<Value> = st
        .store()
        .devices_snapshot()
        .iter()
        .map(|r| json!({"device": r.slug, "bytes": st.store().account_bytes(&r.slug)}))
        .collect();
    json_resp(
        res,
        StatusCode::OK,
        json!({
            "ok": true,
            "used_bytes": st.store().total_bytes(),
            "total_quota_bytes": st.store().quota_bytes(),
            "account_quota_bytes": st.store().account_quota_bytes(),
            "free_bytes": disk_free_bytes(st.store().dest()),
            "active_uploads": st.store().active_uploads(),
            "accounts": accounts,
        }),
    );
}

// ---------------------------------------------------------------------------
// AI search endpoints
// ---------------------------------------------------------------------------

/// Resolve the caller's filters from query params (`device` or `all=1`, `kind`).
/// Search scope: an authenticated user only sees their own account; the local
/// desktop shell (loopback, no token) may pass `device=<account>` or `all=1`.
fn search_filters(
    req: &Request,
    depot: &Depot,
    st: &AppState,
) -> Result<crate::search::rank::Filters, (StatusCode, String)> {
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let want_all = q.get("all").map(|v| v == "1").unwrap_or(false);
    let device = q.get("device").cloned().unwrap_or_default();
    // kind/device accept comma-separated multi-select values (e.g. photos,documents).
    let kinds: Vec<String> = q
        .get("kind")
        .map(|s| {
            s.split(',')
                .map(|k| k.trim().to_lowercase())
                .filter(|k| !k.is_empty() && k != "all")
                .collect()
        })
        .unwrap_or_default();
    let places: Vec<String> = q
        .get("place")
        .map(|s| {
            s.split(',')
                .map(|p| p.trim().to_lowercase())
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut f = crate::search::rank::Filters {
        devices: Vec::new(),
        kinds,
        places,
        geo_hashes: std::collections::HashSet::new(),
        visible: crate::search::visible_hashes(st.store()),
    };
    let logged_in = auth_slug(req, depot).is_some();
    if !logged_in && !is_loopback(req) {
        return Err((StatusCode::UNAUTHORIZED, "login required".into()));
    }
    // Fully shared library: search spans every account unless a device is named.
    if !device.trim().is_empty() {
        for part in device.split(',') {
            let name = part.trim();
            if name.is_empty() {
                continue;
            }
            match st.store().slug_for_device(name) {
                Some(slug) => {
                    if !f.devices.contains(&slug) {
                        f.devices.push(slug);
                    }
                }
                None => return Err((StatusCode::BAD_REQUEST, "unknown device".into())),
            }
        }
    } else if !logged_in && !want_all {
        return Err((StatusCode::BAD_REQUEST, "missing device".into()));
    }
    Ok(f)
}

#[handler]
async fn search_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let query = q.get("q").cloned().unwrap_or_default();
    let Some(engine) = &st.search else {
        // --no-search: still answer with filename matches from the store.
        let limit = q
            .get("limit")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(30)
            .clamp(1, 50);
        let mut filters = match search_filters(req, depot, st) {
            Ok(f) => f,
            Err((code, msg)) => return json_resp(res, code, json!({"ok": false, "error": msg})),
        };
        if !filters.places.is_empty() {
            // No search engine: resolve the place filter from the store-level geo index.
            filters.geo_hashes = crate::search::geo::places_hashes(
                st.store().dest(),
                &filters.places,
                &filters.visible,
                &filters.devices,
            );
        }
        let visible = crate::search::visible_hashes(st.store());
        let titles = crate::search::visible_titles(st.store());
        let hits =
            crate::search::rank::filename_only(query.trim(), &visible, &titles, &filters, limit);
        let mut by_hash: std::collections::HashMap<String, Value> =
            std::collections::HashMap::new();
        for rec in st.store().devices_snapshot() {
            for e in st.store().list(&rec.slug) {
                by_hash.entry(e.hash.clone()).or_insert_with(|| {
                    let mut item = json!({
                        "name": e.name, "stored_as": e.stored_as, "device": rec.slug, "category": e.category,
                        "mime": e.mime, "size": e.size, "received": e.received,
                    });
                    attach_media_meta(st.store(), &mut item, &e.hash);
                    item
                });
            }
        }
        let results: Vec<Value> = hits
            .into_iter()
            .map(|h| {
                let mut r = by_hash
                    .get(&h.hash)
                    .cloned()
                    .unwrap_or_else(|| json!({"name": h.title}));
                r["score"] = json!(h.score);
                r["snippet"] = json!(h.snippet);
                r["badges"] = json!(h.badges);
                r["chunk_ts"] = Value::Null;
                r
            })
            .collect();
        return json_resp(
            res,
            StatusCode::OK,
            json!({"ok": true, "mode": "filename", "results": results, "models_missing": ["embed", "rerank", "asr"], "query": query.trim()}),
        );
    };
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(30);
    let filters = match search_filters(req, depot, st) {
        Ok(f) => f,
        Err((code, msg)) => return json_resp(res, code, json!({"ok": false, "error": msg})),
    };
    let engine = Arc::clone(engine);
    match tokio::task::spawn_blocking(move || engine.search(&query, filters, limit)).await {
        Ok(v) => {
            let status = if v["ok"] == false {
                StatusCode::INTERNAL_SERVER_ERROR
            } else {
                StatusCode::OK
            };
            json_resp(res, status, v)
        }
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

#[handler]
async fn search_voice_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let ct = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !ct.starts_with("audio/wav") {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "expected audio/wav"}),
        );
    }
    let declared = req.header::<usize>("content-length").unwrap_or(0);
    if declared > 2 * 1024 * 1024 {
        return json_resp(
            res,
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"ok": false, "error": "audio clip too large (max 2 MB)"}),
        );
    }
    let body = req
        .payload_with_max_size(2 * 1024 * 1024 + 1)
        .await
        .cloned()
        .unwrap_or_default();
    if body.len() > 2 * 1024 * 1024 {
        return json_resp(
            res,
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"ok": false, "error": "audio clip too large (max 2 MB)"}),
        );
    }
    let Some(engine) = &st.search else {
        return json_resp(
            res,
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(30);
    let filters = match search_filters(req, depot, st) {
        Ok(f) => f,
        Err((code, msg)) => return json_resp(res, code, json!({"ok": false, "error": msg})),
    };
    let engine = Arc::clone(engine);
    match tokio::task::spawn_blocking(move || engine.voice_search(&body, filters, limit)).await {
        Ok(Ok(v)) => json_resp(res, StatusCode::OK, v),
        Ok(Err((code, msg))) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            json_resp(res, status, json!({"ok": false, "error": msg}))
        }
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

/// Live streaming voice search: POST one chunk of raw 16 kHz mono i16 LE PCM per call.
/// Query: `id` (client session id), `device`/`all=1`/`kind` (same filters as
/// `/api/search`), `final=1` on the last chunk. Each call returns the live transcript
/// so the UI can show words as they are recognized; the final call returns search
/// results too.
#[handler]
async fn search_voice_stream_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let ct = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // Accept raw PCM (audio/pcm, application/octet-stream) or WAV-as-pcm; the client
    // sends raw i16 LE captured PCM.
    if ct.starts_with("multipart/") {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "send raw audio/pcm, not multipart"}),
        );
    }
    let declared = req.header::<usize>("content-length").unwrap_or(0);
    if declared > 2 * 1024 * 1024 {
        return json_resp(
            res,
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"ok": false, "error": "audio chunk too large"}),
        );
    }
    let Some(engine) = &st.search else {
        return json_resp(
            res,
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let id = q.get("id").cloned().unwrap_or_default();
    let final_chunk = q.get("final").map(|v| v == "1").unwrap_or(false);
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(30);
    let filters = match search_filters(req, depot, st) {
        Ok(f) => f,
        Err((code, msg)) => return json_resp(res, code, json!({"ok": false, "error": msg})),
    };
    let body = req
        .payload_with_max_size(2 * 1024 * 1024 + 1)
        .await
        .cloned()
        .unwrap_or_default();
    if body.len() > 2 * 1024 * 1024 {
        return json_resp(
            res,
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"ok": false, "error": "audio chunk too large"}),
        );
    }
    let engine = Arc::clone(engine);
    match tokio::task::spawn_blocking(move || {
        engine.voice_stream_chunk(&id, &body, final_chunk, filters, limit)
    })
    .await
    {
        Ok(Ok(v)) => json_resp(res, StatusCode::OK, v),
        Ok(Err((code, msg))) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            json_resp(res, status, json!({"ok": false, "error": msg}))
        }
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

#[handler]
async fn search_status_handler(depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    match &st.search {
        Some(e) => json_resp(res, StatusCode::OK, e.status()),
        None => json_resp(
            res,
            StatusCode::OK,
            json!({"ready": false, "models": {"embed": "missing", "rerank": "missing", "asr": "missing", "faces": "missing"}, "indexed": 0, "skipped": 0, "failed": 0, "pending": 0, "dim": 256}),
        ),
    }
}

#[handler]
async fn search_models_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::OK,
            json!({"ok": true, "models": [], "models_dir": "", "owned": false}),
        );
    };
    let models: Vec<Value> = e
        .models_list()
        .into_iter()
        .map(|mut m| {
            if let Some(id) = m["id"].as_str() {
                m["progress"] = e.download_progress(id);
            }
            m
        })
        .collect();
    json_resp(
        res,
        StatusCode::OK,
        json!({
            "ok": true, "models": models,
            "models_dir": e.cfg.models_dir.to_string_lossy(), "owned": e.cfg.owned_models_dir,
        }),
    );
}

#[handler]
async fn search_model_download_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    let id = req.param::<String>("id").unwrap_or_default();
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    match e.download_model(&id) {
        Ok(()) => json_resp(res, StatusCode::OK, json!({"ok": true, "id": id})),
        Err(msg) => json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": msg}),
        ),
    }
}

#[handler]
async fn search_model_remove_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    let id = req.param::<String>("id").unwrap_or_default();
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    match e.remove_model(&id) {
        Ok(()) => json_resp(res, StatusCode::OK, json!({"ok": true, "id": id})),
        Err(msg) => json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": msg}),
        ),
    }
}

#[handler]
async fn search_reindex_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    if let Some(e) = &st.search {
        e.reindex();
    }
    json_resp(res, StatusCode::OK, json!({"ok": true}))
}

#[handler]
async fn search_model_cancel_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    let id = req.param::<String>("id").unwrap_or_default();
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    json_resp(
        res,
        StatusCode::OK,
        json!({"ok": true, "cancelling": e.cancel_download(&id)}),
    )
}

#[handler]
async fn search_settings_get_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let st = state(depot);
    match &st.search {
        Some(e) => json_resp(res, StatusCode::OK, e.settings_json()),
        None => json_resp(
            res,
            StatusCode::OK,
            json!({"ok": true, "indexing_enabled": false, "hf_base_url": null, "models": {}, "external": {}}),
        ),
    }
}

#[handler]
async fn search_settings_post_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let body: Value = req.parse_json().await.unwrap_or(json!({}));
    let Some(e) = &state(depot).search else {
        return json_resp(
            res,
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    let mut bad = |msg: String| {
        json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": msg}),
        )
    };
    if let Some(on) = body.get("indexing_enabled").and_then(|v| v.as_bool()) {
        if let Err(msg) = e.set_indexing_enabled(on) {
            return bad(msg);
        }
    }
    if body.get("hf_base_url").is_some() {
        if e.mirror_locked_by_env() {
            return bad("download host is set by --hf-base-url / FILESERVER_HF_BASE_URL".into());
        }
        let url = body.get("hf_base_url").and_then(|v| v.as_str());
        if let Err(msg) = e.set_mirror_url(url) {
            return bad(msg);
        }
    }
    // Per-model folder override: {"model_id": "embed-gguf", "dir": "/path" | null}
    if let Some(id) = body.get("model_id").and_then(|v| v.as_str()) {
        if body.get("dir").is_some() {
            let dir = body.get("dir").and_then(|v| v.as_str());
            if let Err(msg) = e.set_model_dir(id, dir) {
                return bad(msg);
            }
        }
        if body.get("repo_url").is_some() {
            let repo = body.get("repo_url").and_then(|v| v.as_str());
            if let Err(msg) = e.set_model_repo_url(id, repo) {
                return bad(msg);
            }
        }
    }
    // External endpoint: {"role": "embed", "base_url": "..." | null, "ext_model": "..."}
    if let Some(role) = body.get("role").and_then(|v| v.as_str()) {
        let base = body.get("base_url").and_then(|v| v.as_str());
        let model = body.get("ext_model").and_then(|v| v.as_str());
        let key = body.get("ext_key").and_then(|v| v.as_str());
        if let Err(msg) = e.set_external(role, base, model, key) {
            return bad(msg);
        }
    }
    json_resp(res, StatusCode::OK, e.settings_json())
}

/// Probe an external OpenAI-compatible endpoint (loopback-only): tries
/// `{base}/models` and a 1-vector embeddings call for the embed role.
#[handler]
async fn search_external_test_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let body: Value = req.parse_json().await.unwrap_or(json!({}));
    let base = body
        .get("base_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .trim_end_matches('/')
        .to_string();
    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let api_key = body
        .get("api_key")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "base_url must start with http:// or https://"}),
        );
    }
    let _ = depot;
    let r = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let client = crate::search::external::ExternalClient::new(&base, &api_key)
            .map_err(|e| e.to_string())?;
        let reachable = crate::search::external::ping(&base, &api_key);
        let m = if model.is_empty() { "default".to_string() } else { model };
        let embed = client
            .embed_texts(&m, &["ping".to_string()])
            .map(|v| v.first().map(|x| x.len()).unwrap_or(0))
            .map_err(|e| e.to_string());
        Ok(json!({"reachable": reachable, "embed_ok": embed.is_ok(), "dim": embed.clone().unwrap_or(0), "embed_error": embed.err()}))
    })
    .await;
    match r {
        Ok(Ok(v)) => json_resp(res, StatusCode::OK, json!({"ok": true, "result": v})),
        Ok(Err(msg)) => json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": msg}),
        ),
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

#[handler]
async fn search_forget_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "localhost only"}),
        );
    }
    let body: Value = req.parse_json().await.unwrap_or(json!({}));
    let hash = body.get("hash").and_then(|v| v.as_str()).unwrap_or("");
    if hash.is_empty() {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "hash required"}),
        );
    }
    let st = state(depot);
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    let removed = e.forget(hash);
    json_resp(res, StatusCode::OK, json!({"ok": true, "removed": removed}))
}

// ---------------------------------------------------------------------------
// Face recognition: labels, tagging, people
// ---------------------------------------------------------------------------

/// GET /api/faces?hash=<hash> — faces detected in one photo (bboxes in image
/// pixels) with their label (explicit tag or recognized person name).
#[handler]
async fn faces_get_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::UNAUTHORIZED,
            json!({"ok": false, "error": "login required"}),
        );
    }
    let hash = q_or_header(req, "hash", "x-hash");
    if hash.is_empty() {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "hash required"}),
        );
    }
    let st = state(depot);
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::OK,
            json!({"ok": true, "hash": hash, "faces": [], "model_ready": false}),
        );
    };
    let engine = Arc::clone(e);
    let h = hash.clone();
    match tokio::task::spawn_blocking(move || engine.faces_json(&h)).await {
        Ok(v) => json_resp(res, StatusCode::OK, v),
        Err(err) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": err.to_string()}),
        ),
    }
}

/// POST /api/faces/tag {hash, index, name} — tag face `index` of `hash` as `name`
/// (empty name clears the tag). Tagging teaches the person so the same face is
/// recognized in other photos.
#[handler]
async fn faces_tag_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::UNAUTHORIZED,
            json!({"ok": false, "error": "login required"}),
        );
    }
    let body: Value = req.parse_json().await.unwrap_or(json!({}));
    let hash = body
        .get("hash")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let idx = body.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if hash.is_empty() {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "hash required"}),
        );
    }
    let st = state(depot);
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    let engine = Arc::clone(e);
    match tokio::task::spawn_blocking(move || engine.tag_face(&hash, idx, &name)).await {
        Ok(Ok(v)) => json_resp(res, StatusCode::OK, v),
        Ok(Err(msg)) => json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": msg}),
        ),
        Err(err) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": err.to_string()}),
        ),
    }
}

/// GET /api/faces/people — named people and how many reference faces each has.
#[handler]
async fn people_list_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::UNAUTHORIZED,
            json!({"ok": false, "error": "login required"}),
        );
    }
    let st = state(depot);
    match &st.search {
        Some(e) => json_resp(res, StatusCode::OK, e.people_json()),
        None => json_resp(res, StatusCode::OK, json!({"ok": true, "people": []})),
    }
}

/// DELETE /api/faces/people/{id} — remove a person (clears all its tags).
#[handler]
async fn people_delete_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::UNAUTHORIZED,
            json!({"ok": false, "error": "login required"}),
        );
    }
    let _id = req.param::<String>("id").unwrap_or_default();
    let st = state(depot);
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    let engine = Arc::clone(e);
    match tokio::task::spawn_blocking(move || engine.delete_person(&_id)).await {
        Ok(Ok(v)) => json_resp(res, StatusCode::OK, v),
        Ok(Err(msg)) => json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": msg}),
        ),
        Err(err) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": err.to_string()}),
        ),
    }
}

/// GET /api/faces/crop?hash=&index= — JPEG thumbnail of one face.
#[handler]
async fn face_crop_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::UNAUTHORIZED,
            json!({"ok": false, "error": "login required"}),
        );
    }
    let hash = q_or_header(req, "hash", "x-hash");
    let idx = q_or_header(req, "index", "x-index")
        .parse::<usize>()
        .unwrap_or(0);
    let st = state(depot);
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "search disabled"}),
        );
    };
    let engine = Arc::clone(e);
    match tokio::task::spawn_blocking(move || engine.face_crop_jpeg(&hash, idx)).await {
        Ok(Ok(bytes)) => {
            cors(res);
            res.headers_mut()
                .insert("content-type", HeaderValue::from_static("image/jpeg"));
            res.headers_mut().insert(
                "cache-control",
                HeaderValue::from_static("private, max-age=300"),
            );
            res.render(Bytes::from(bytes));
        }
        Ok(Err(msg)) => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": msg}),
        ),
        Err(err) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": err.to_string()}),
        ),
    }
}

// ---------- geo ----------

/// GET /api/geo?hash=<hash> — coordinates + resolved place for one photo/video.
#[handler]
async fn geo_get_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let hash = q_or_header(req, "hash", "x-hash");
    if hash.is_empty() {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "hash required"}),
        );
    }
    let st = state(depot);
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::OK,
            json!({"ok": true, "hash": hash, "place": null}),
        );
    };
    let engine = Arc::clone(e);
    let h = hash.clone();
    match tokio::task::spawn_blocking(move || engine.geo_json(&h)).await {
        Ok(v) => json_resp(res, StatusCode::OK, v),
        Err(err) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": err.to_string()}),
        ),
    }
}

/// GET /api/geo/places — places in the visible library with counts (for a
/// "places" picker / location filter): [{key,label,city,country,cc,lat,lon,count,hashes}].
#[handler]
async fn geo_places_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let st = state(depot);
    let Some(e) = &st.search else {
        return json_resp(res, StatusCode::OK, json!({"ok": true, "places": []}));
    };
    // Same scope rules as /api/search (logged-in family or loopback).
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let device = q.get("device").cloned().unwrap_or_default();
    let mut filters = crate::search::rank::Filters {
        visible: crate::search::visible_hashes(st.store()),
        ..Default::default()
    };
    if !device.trim().is_empty() {
        for part in device.split(',') {
            let name = part.trim();
            if name.is_empty() {
                continue;
            }
            match st.store().slug_for_device(name) {
                Some(slug) => {
                    if !filters.devices.contains(&slug) {
                        filters.devices.push(slug);
                    }
                }
                None => {
                    return json_resp(
                        res,
                        StatusCode::BAD_REQUEST,
                        json!({"ok": false, "error": "unknown device"}),
                    )
                }
            }
        }
    }
    let engine = Arc::clone(e);
    match tokio::task::spawn_blocking(move || engine.geo_places(&filters)).await {
        Ok(places) => json_resp(res, StatusCode::OK, json!({"ok": true, "places": places})),
        Err(err) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": err.to_string()}),
        ),
    }
}

/// GET /api/geo/near?lat=&lon=&radius_km= — visible files within the radius.
#[handler]
async fn geo_near_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let st = state(depot);
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let lat = q.get("lat").and_then(|v| v.parse::<f64>().ok());
    let lon = q.get("lon").and_then(|v| v.parse::<f64>().ok());
    let radius = q
        .get("radius_km")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(50.0)
        .clamp(0.5, 20000.0);
    let (Some(lat), Some(lon)) = (lat, lon) else {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "lat and lon required"}),
        );
    };
    let Some(e) = &st.search else {
        return json_resp(
            res,
            StatusCode::OK,
            json!({"ok": true, "hashes": [], "items": []}),
        );
    };
    let mut filters = crate::search::rank::Filters {
        visible: crate::search::visible_hashes(st.store()),
        ..Default::default()
    };
    let device = q.get("device").cloned().unwrap_or_default();
    if !device.trim().is_empty() {
        for part in device.split(',') {
            let name = part.trim();
            if name.is_empty() {
                continue;
            }
            match st.store().slug_for_device(name) {
                Some(slug) => {
                    if !filters.devices.contains(&slug) {
                        filters.devices.push(slug);
                    }
                }
                None => {
                    return json_resp(
                        res,
                        StatusCode::BAD_REQUEST,
                        json!({"ok": false, "error": "unknown device"}),
                    )
                }
            }
        }
    }
    let engine = Arc::clone(e);
    let hashes = match tokio::task::spawn_blocking(move || {
        engine.geo_near(lat, lon, radius, &filters)
    })
    .await
    {
        Ok(h) => h,
        Err(err) => {
            return json_resp(
                res,
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"ok": false, "error": err.to_string()}),
            )
        }
    };
    // Attach library metadata for each hash (first visible copy).
    let mut items: Vec<Value> = Vec::new();
    let live = live_media(st.store());
    for rec in st.store().devices_snapshot() {
        for en in st.store().list(&rec.slug) {
            if hashes.contains(&en.hash) && live.contains(&(rec.slug.clone(), en.stored_as.clone()))
            {
                let mut v = json!({
                    "name": en.name, "hash": en.hash, "stored_as": en.stored_as, "device": rec.slug,
                    "category": en.category, "mime": en.mime, "size": en.size, "received": en.received,
                });
                attach_media_meta(st.store(), &mut v, &en.hash);
                if let Some(e) = &st.search {
                    if let Some(p) = e.geo_place_for(&en.hash) {
                        v["place"] = serde_json::to_value(p).unwrap_or_default();
                    }
                }
                items.push(v);
            }
        }
    }
    json_resp(
        res,
        StatusCode::OK,
        json!({"ok": true, "hashes": hashes, "items": items}),
    )
}

// ---------- reels ----------

use std::collections::HashSet;

fn reels_engine(st: &AppState) -> Option<&Arc<crate::reels::ReelsEngine>> {
    st.reels.as_ref()
}

fn reels_disabled(res: &mut Response) {
    json_resp(
        res,
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"ok": false, "error": "reels disabled"}),
    );
}

/// Live `(device, stored_as)` keys across every account.
fn live_media(store: &Store) -> HashSet<(String, String)> {
    let mut out = HashSet::new();
    for dev in store.devices_snapshot() {
        for e in store.list(&dev.slug) {
            out.insert((dev.slug.clone(), e.stored_as.clone()));
        }
    }
    out
}

/// Reels outside `[today - 30d, today]` (or with unparseable dates) are not served.
fn reel_in_window(date: &str, today: &str) -> bool {
    let (Some(d), Some(t)) = (
        chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok(),
        chrono::NaiveDate::parse_from_str(today, "%Y-%m-%d").ok(),
    ) else {
        return false;
    };
    d <= t && d >= t - chrono::Duration::days(30)
}

/// A reel as served: outside the 30-day window → None; stale items (no longer in
/// the library) are dropped; `device` narrows to that account's items; reels left
/// empty → None.
fn visible_reel(
    mut reel: crate::reels::Reel,
    live: &HashSet<(String, String)>,
    device: Option<&str>,
    today: &str,
) -> Option<crate::reels::Reel> {
    if !reel_in_window(&reel.date, today) {
        return None;
    }
    reel.items.retain(|it| {
        live.contains(&(it.device.clone(), it.stored_as.clone()))
            && device.map(|d| it.device == d).unwrap_or(true)
    });
    (!reel.items.is_empty()).then_some(reel)
}

fn reel_json(reel: &crate::reels::Reel) -> Value {
    let cover = reel
        .items
        .iter()
        .find(|it| it.kind == "photo")
        .map(|it| json!({"device": it.device, "stored_as": it.stored_as}));
    let mp4_url = reel
        .mp4
        .as_ref()
        .map(|_| format!("/api/reels/{}/mp4", reel.id));
    let items: Vec<Value> = reel
        .items
        .iter()
        .map(|it| {
            let mut v = serde_json::to_value(it).unwrap_or_default();
            v["url"] = json!(format!(
                "/api/download/{}?device={}&inline=1",
                percent_encode(&it.stored_as),
                percent_encode(&it.device)
            ));
            v
        })
        .collect();
    let mut v = serde_json::to_value(reel).unwrap_or_default();
    v["items"] = json!(items);
    v["cover"] = json!(cover);
    v["mp4_url"] = json!(mp4_url);
    v["audio_url"] = json!(reel
        .audio
        .as_ref()
        .map(|_| format!("/api/reels/{}/audio", reel.id)));
    v
}

fn filter_reel(
    reel: crate::reels::Reel,
    live: &HashSet<(String, String)>,
    device: Option<&str>,
    today: &str,
) -> Option<Value> {
    visible_reel(reel, live, device, today).map(|r| reel_json(&r))
}

fn reels_today(engine: &crate::reels::ReelsEngine) -> String {
    crate::reels::today_local(engine.config().tz_offset_hours)
}

/// Requested account from `x-device` (phone) or `?device=` (desktop); empty = family.
fn requested_device(req: &Request) -> String {
    let hdr = req
        .headers()
        .get("x-device")
        .and_then(|v| v.to_str().ok())
        .map(urlencoding_decode)
        .unwrap_or_default();
    if !hdr.is_empty() {
        return hdr;
    }
    req.uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default()
        .get("device")
        .cloned()
        .unwrap_or_default()
}

#[handler]
async fn reels_list_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(30);
    let raw_dev = requested_device(req);
    let device = if raw_dev.is_empty() {
        None
    } else {
        match st.store().slug_for_device(&raw_dev) {
            Some(slug) => Some(slug),
            None => {
                return json_resp(
                    res,
                    StatusCode::OK,
                    json!({"ok": true, "count": 0, "reels": []}),
                )
            }
        }
    };
    let place = q.get("place").cloned().unwrap_or_default();
    let person = q.get("person").cloned().unwrap_or_default();
    let live = live_media(st.store());
    let today = reels_today(engine);
    let reels: Vec<Value> = engine
        .reels_store()
        .list(None)
        .into_iter()
        .filter(|r| {
            place.trim().is_empty()
                || r.place
                    .as_deref()
                    .map(|p| p.eq_ignore_ascii_case(place.trim()))
                    .unwrap_or(false)
        })
        .filter(|r| {
            person.trim().is_empty()
                || r.person
                    .as_deref()
                    .map(|p| p.eq_ignore_ascii_case(person.trim()))
                    .unwrap_or(false)
        })
        .filter_map(|r| filter_reel(r, &live, device.as_deref(), &today))
        .take(limit)
        .collect();
    json_resp(
        res,
        StatusCode::OK,
        json!({"ok": true, "count": reels.len(), "reels": reels}),
    )
}

#[handler]
async fn reels_detail_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let id = req.param::<String>("id").unwrap_or_default();
    let raw_dev = requested_device(req);
    let device = if raw_dev.is_empty() {
        None
    } else {
        match st.store().slug_for_device(&raw_dev) {
            Some(slug) => Some(slug),
            None => {
                return json_resp(
                    res,
                    StatusCode::NOT_FOUND,
                    json!({"ok": false, "error": "not found"}),
                )
            }
        }
    };
    let live = live_media(st.store());
    let today = reels_today(engine);
    match engine
        .reels_store()
        .get(&id)
        .and_then(|r| filter_reel(r, &live, device.as_deref(), &today))
    {
        Some(reel) => json_resp(res, StatusCode::OK, json!({"ok": true, "reel": reel})),
        None => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        ),
    }
}

#[handler]
async fn reels_save_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let body: Value = req.parse_json().await.unwrap_or(json!({}));
    let hash = body.get("hash").and_then(|v| v.as_str()).unwrap_or("");
    if hash.is_empty()
        || hash.len() > 128
        || !hash
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "hash required"}),
        );
    }
    engine.reels_store().record_save(hash);
    json_resp(res, StatusCode::OK, json!({"ok": true}))
}

async fn reels_item_update(
    req: &mut Request,
    depot: &mut Depot,
    res: &mut Response,
    restore: bool,
) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let id = req.param::<String>("id").unwrap_or_default();
    let body: Value = req.parse_json().await.unwrap_or(json!({}));
    let device = body.get("device").and_then(|v| v.as_str()).unwrap_or("");
    let stored_as = body.get("stored_as").and_then(|v| v.as_str()).unwrap_or("");
    if device.is_empty() || stored_as.is_empty() {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "device and stored_as required"}),
        );
    }
    let device = match st.store().slug_for_device(device) {
        Some(slug) => slug,
        None => return auth_err(res, (StatusCode::BAD_REQUEST, "unknown device")),
    };
    let updated = if restore {
        let item = match body.get("item") {
            None | Some(Value::Null) => None,
            Some(v) => match serde_json::from_value::<crate::reels::ReelItem>(v.clone()) {
                Ok(mut it) => {
                    // identity comes from the request, never from the client payload
                    it.device = device.clone();
                    it.stored_as = stored_as.to_string();
                    it.added_by = "restored".into();
                    Some(it)
                }
                Err(_) => {
                    return json_resp(
                        res,
                        StatusCode::BAD_REQUEST,
                        json!({"ok": false, "error": "invalid item"}),
                    )
                }
            },
        };
        engine
            .reels_store()
            .restore_item(&id, &device, stored_as, item)
    } else {
        engine.reels_store().remove_item(&id, &device, stored_as)
    };
    let live = live_media(st.store());
    let today = reels_today(engine);
    match updated.and_then(|r| filter_reel(r, &live, None, &today)) {
        Some(reel) => json_resp(res, StatusCode::OK, json!({"ok": true, "reel": reel})),
        None => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        ),
    }
}

#[handler]
async fn reels_remove_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    reels_item_update(req, depot, res, false).await
}

#[handler]
async fn reels_restore_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    reels_item_update(req, depot, res, true).await
}

fn assets_dir_of(st: &AppState, engine: &crate::reels::ReelsEngine) -> PathBuf {
    engine
        .assets_dir()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| {
            st.index_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("assets"))
                .to_path_buf()
        })
}

#[handler]
async fn reels_audio_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let id = req.param::<String>("id").unwrap_or_default();
    if engine.reels_store().get(&id).is_none() {
        return json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        );
    }
    let body: Value = req.parse_json().await.unwrap_or(json!({}));
    let source = body.get("source").and_then(|v| v.as_str()).unwrap_or("");
    let audio: Option<crate::reels::ReelAudio> = match source {
        "none" => None,
        "library" => {
            let sha = body.get("sha").and_then(|v| v.as_str()).unwrap_or("");
            let stored_as_in = body.get("stored_as").and_then(|v| v.as_str());
            let choices = crate::reels::music::available_audio(st.store());
            let found = choices.iter().find(|c| {
                (!sha.is_empty() && c.sha == sha)
                    || stored_as_in.map(|s| c.stored_as == s).unwrap_or(false)
            });
            let Some(c) = found else {
                return json_resp(
                    res,
                    StatusCode::NOT_FOUND,
                    json!({"ok": false, "error": "unknown audio"}),
                );
            };
            Some(crate::reels::ReelAudio {
                source: "library".into(),
                sha: c.sha.clone(),
                name: c.name.clone(),
                title: None,
                artist: None,
                license: None,
                url: None,
                sha_file: c.stored_as.clone(),
            })
        }
        "online" => {
            let track_id = body
                .get("track_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let cfg = engine.config();
            if !cfg.allow_online_music {
                return json_resp(
                    res,
                    StatusCode::BAD_REQUEST,
                    json!({"ok": false, "error": "online music disabled"}),
                );
            }
            let assets = assets_dir_of(st, engine);
            let reels_dir = engine.reels_dir().to_path_buf();
            let tracks = match tokio::task::spawn_blocking(move || {
                crate::reels::music::load_catalogue(&assets, &reels_dir, &cfg)
            })
            .await
            {
                Ok(t) => t,
                Err(e) => {
                    return json_resp(
                        res,
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({"ok": false, "error": e.to_string()}),
                    )
                }
            };
            let Some(track) = tracks.into_iter().find(|t| t.id == track_id) else {
                return json_resp(
                    res,
                    StatusCode::NOT_FOUND,
                    json!({"ok": false, "error": "unknown track"}),
                );
            };
            let audio_dir = engine.reels_dir().join("audio");
            let track_for_dl = track.clone();
            match tokio::task::spawn_blocking(move || {
                crate::reels::music::ensure_downloaded(&track_for_dl, &audio_dir)
            })
            .await
            {
                Ok(Ok((sha, sha_file))) => Some(crate::reels::ReelAudio {
                    source: "online".into(),
                    sha,
                    name: sha_file.clone(),
                    title: Some(track.title.clone()),
                    artist: Some(track.artist.clone()),
                    license: Some(track.license.clone()),
                    url: Some(track.url.clone()),
                    sha_file,
                }),
                Ok(Err(e)) => {
                    return json_resp(
                        res,
                        StatusCode::BAD_REQUEST,
                        json!({"ok": false, "error": e}),
                    )
                }
                Err(e) => {
                    return json_resp(
                        res,
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({"ok": false, "error": e.to_string()}),
                    )
                }
            }
        }
        _ => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": "source must be library, online or none"}),
            )
        }
    };
    let Some(updated) = engine.reels_store().set_audio(&id, audio) else {
        return json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        );
    };
    let live = live_media(st.store());
    let today = reels_today(engine);
    match filter_reel(updated, &live, None, &today) {
        Some(reel) => json_resp(res, StatusCode::OK, json!({"ok": true, "reel": reel})),
        None => json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "not found"}),
        ),
    }
}

#[handler]
async fn reels_export_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let id = req.param::<String>("id").unwrap_or_default();
    match engine.start_export(&id) {
        Ok(()) => json_resp(
            res,
            StatusCode::OK,
            json!({"ok": true, "status": "rendering"}),
        ),
        Err(e) => json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": e}),
        ),
    }
}

/// Serve a file with `Range: bytes=a-b` support (206) or the whole file (200).
async fn serve_media_file(
    req: &Request,
    res: &mut Response,
    path: &std::path::Path,
    mime: &'static str,
) -> bool {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let total = meta.len();
    let mut start = 0u64;
    let mut end = total.saturating_sub(1);
    let mut partial = false;
    if let Some(r) = req.headers().get("range").and_then(|v| v.to_str().ok()) {
        if let Some(spec) = r.strip_prefix("bytes=") {
            let first = spec.split(',').next().unwrap_or("").trim();
            let parsed = first.split_once('-').and_then(|(a, b)| {
                if a.is_empty() {
                    let n = b.parse::<u64>().ok()?;
                    (n > 0 && total > 0).then(|| (total.saturating_sub(n), total - 1))
                } else {
                    let s = a.parse::<u64>().ok()?;
                    if s >= total {
                        return None;
                    }
                    let e = if b.is_empty() {
                        total - 1
                    } else {
                        b.parse::<u64>().ok()?.min(total - 1)
                    };
                    (e >= s).then_some((s, e))
                }
            });
            match parsed {
                Some((s, e)) => {
                    start = s;
                    end = e;
                    partial = true;
                }
                None => {
                    if let Ok(v) = HeaderValue::from_str(&format!("bytes */{}", total)) {
                        res.headers_mut().insert("content-range", v);
                    }
                    json_resp(
                        res,
                        StatusCode::RANGE_NOT_SATISFIABLE,
                        json!({"ok": false, "error": "range not satisfiable"}),
                    );
                    return true;
                }
            }
        }
    }
    let len = if total == 0 {
        0
    } else {
        end.saturating_sub(start) + 1
    };
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    if partial && f.seek(SeekFrom::Start(start)).is_err() {
        json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": "seek failed"}),
        );
        return true;
    }
    let mut buf = Vec::with_capacity(len as usize);
    if len > 0 && f.take(len).read_to_end(&mut buf).is_err() {
        json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": "read failed"}),
        );
        return true;
    }
    cors(res);
    res.headers_mut()
        .insert("content-type", HeaderValue::from_static(mime));
    res.headers_mut()
        .insert("accept-ranges", HeaderValue::from_static("bytes"));
    if partial {
        res.status_code(StatusCode::PARTIAL_CONTENT);
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {}-{}/{}", start, end, total)) {
            res.headers_mut().insert("content-range", v);
        }
    }
    res.headers_mut().insert(
        "content-length",
        HeaderValue::from_str(&len.to_string()).unwrap_or(HeaderValue::from_static("0")),
    );
    res.render(Bytes::from(buf));
    true
}

#[handler]
async fn reels_mp4_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let id = req.param::<String>("id").unwrap_or_default();
    let not_ready = |res: &mut Response| {
        json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "mp4 not ready"}),
        )
    };
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return not_ready(res);
    }
    let ready = engine
        .reels_store()
        .get(&id)
        .and_then(|r| filter_reel(r, &live_media(st.store()), None, &reels_today(engine)))
        .map(|v| v["mp4"].is_string())
        .unwrap_or(false);
    if !ready {
        return not_ready(res);
    }
    let path = engine.reels_dir().join(&id).join("reel.mp4");
    if !serve_media_file(req, res, &path, "video/mp4").await {
        not_ready(res);
    }
}

/// Serve the reel's picked music: online → `<reels>/audio/<sha_file>`; library → the
/// live uploaded audio file (`stored_as == sha_file` or `hash == sha`).
#[handler]
async fn reels_audio_get_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let id = req.param::<String>("id").unwrap_or_default();
    let not_found = |res: &mut Response| {
        json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "no audio"}),
        )
    };
    let live = live_media(st.store());
    let today = reels_today(engine);
    let raw_dev = requested_device(req);
    let device = if raw_dev.is_empty() {
        None
    } else {
        match st.store().slug_for_device(&raw_dev) {
            Some(slug) => Some(slug),
            None => return not_found(res),
        }
    };
    let Some(audio) = engine
        .reels_store()
        .get(&id)
        .and_then(|r| visible_reel(r, &live, device.as_deref(), &today))
        .and_then(|r| r.audio)
    else {
        return not_found(res);
    };
    let safe = |n: &str| !n.is_empty() && !n.contains(['/', '\\']) && !n.contains("..");
    let path = if audio.source == "online" {
        if !safe(&audio.sha_file) {
            return not_found(res);
        }
        engine.reels_dir().join("audio").join(&audio.sha_file)
    } else {
        let mut all = Vec::new();
        for dev in st.store().devices_snapshot() {
            for e in st.store().list(&dev.slug) {
                all.push((dev.slug.clone(), e));
            }
        }
        let pick = |pred: &dyn Fn(&crate::store::FileEntry) -> bool| {
            all.iter()
                .find(|(_, e)| pred(e))
                .map(|(slug, e)| st.store().files_dir(slug).join(&e.stored_as))
        };
        match pick(&|e| safe(&audio.sha_file) && e.stored_as == audio.sha_file)
            .or_else(|| pick(&|e| !audio.sha.is_empty() && e.hash == audio.sha))
        {
            Some(p) => p,
            None => return not_found(res),
        }
    };
    let mime = mime_for_name(&audio.sha_file);
    if !serve_media_file(req, res, &path, mime).await {
        not_found(res);
    }
}

#[handler]
async fn reels_generate_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "loopback only"}),
        );
    }
    let engine = Arc::clone(engine);
    let today = crate::reels::today_local(engine.config().tz_offset_hours);
    match tokio::task::spawn_blocking(move || engine.generate_now(&today)).await {
        Ok(n) => json_resp(res, StatusCode::OK, json!({"ok": true, "generated": n})),
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

#[handler]
async fn reels_music_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let mood = q.get("mood").cloned().unwrap_or_default();
    let lang = q.get("lang").cloned().unwrap_or_default();
    let query = q.get("q").cloned().unwrap_or_default();
    let sort = q.get("sort").cloned().unwrap_or_default();
    let offset: usize = q.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
    // Catalogue paging: the bundled catalogue has thousands of tracks, so `all`
    // is a page (default 100, max 500). `limit=0` returns every match.
    let limit_raw: usize = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(100);
    let limit = if limit_raw == 0 {
        usize::MAX
    } else {
        limit_raw.min(500)
    };
    let raw_dev = requested_device(req);
    let device = if raw_dev.is_empty() {
        None
    } else {
        match st.store().slug_for_device(&raw_dev) {
            Some(slug) => Some(slug),
            None => {
                return json_resp(
                    res,
                    StatusCode::OK,
                    json!({"ok": true, "uploaded": [], "suggested": [], "all": [], "total": 0, "offset": 0, "limit": limit_raw}),
                )
            }
        }
    };
    let uploaded: Vec<Value> = crate::reels::music::available_audio(st.store())
        .into_iter()
        .filter(|c| device.as_deref().map(|d| c.device == d).unwrap_or(true))
        .map(
            |c| json!({"sha": c.sha, "name": c.name, "stored_as": c.stored_as, "device": c.device}),
        )
        .collect();
    let cfg = engine.config();
    let account = if let Some(slug) = auth_slug(req, depot) {
        slug
    } else {
        // Loopback desktop: same bucket the play handler writes to.
        device.clone().unwrap_or_else(|| "local".to_string())
    };
    let reels_dir_now = engine.reels_dir().to_path_buf();
    let plays = tokio::task::spawn_blocking(move || {
        crate::reels::music::play_counts(&reels_dir_now, &account)
    })
    .await
    .unwrap_or_default();
    let plays_for_json = plays.clone();
    let track_json = move |t: &crate::reels::music::Track| {
        json!({
            "id": t.id, "title": t.title, "artist": t.artist, "license": t.license,
            "url": t.url, "duration": t.duration, "tags": t.tags, "lang": t.lang,
            "quality": t.quality, "album": t.album,
            "popularity": t.popularity + plays_for_json.get(&t.id).copied().unwrap_or(0) * 1000,
            "plays": plays_for_json.get(&t.id).copied().unwrap_or(0),
        })
    };
    const SUGGEST_LIMIT: usize = 40;
    let (suggested, all, total, curated): (Vec<Value>, Vec<Value>, usize, Vec<Value>) =
        if cfg.allow_online_music {
            let assets = assets_dir_of(st, engine);
            let reels_dir = engine.reels_dir().to_path_buf();
            let cfg2 = cfg.clone();
            let tracks = tokio::task::spawn_blocking(move || {
                crate::reels::music::load_catalogue(&assets, &reels_dir, &cfg2)
            })
            .await
            .unwrap_or_default();
            let today = crate::reels::today_local(cfg.tz_offset_hours);
            let mood_opt = (!mood.trim().is_empty()).then_some(mood.as_str());
            let lang_opt = (!lang.trim().is_empty()).then_some(lang.as_str());
            let q_opt = (!query.trim().is_empty()).then_some(query.as_str());
            let sort_opt = (!sort.trim().is_empty()).then_some(sort.as_str());
            let suggested: Vec<Value> =
                crate::reels::music::suggest_with(&tracks, mood_opt, lang_opt, &today)
                    .iter()
                    .take(SUGGEST_LIMIT)
                    .map(&track_json)
                    .collect();
            let mut matched = crate::reels::music::filter_tracks(&tracks, q_opt, lang_opt);
            crate::reels::music::sort_tracks(&mut matched, sort_opt, &plays);
            let total = matched.len();
            let page: Vec<Value> = matched
                .iter()
                .skip(offset)
                .take(limit)
                .map(&track_json)
                .collect();
            let curated: Vec<Value> = crate::reels::music::curated_playlists(&tracks, &plays)
                .into_iter()
                .map(|(id, name, list)| {
                    json!({
                        "id": id, "name": name, "curated": true, "count": list.len(),
                        "tracks": list.iter().map(&track_json).collect::<Vec<_>>(),
                    })
                })
                .collect();
            (suggested, page, total, curated)
        } else {
            (Vec::new(), Vec::new(), 0, Vec::new())
        };
    let updated_at = crate::reels::music::catalogue_updated_at(&assets_dir_of(st, engine));
    json_resp(
        res,
        StatusCode::OK,
        json!({
            "ok": true, "uploaded": uploaded, "suggested": suggested, "all": all,
            "total": total, "offset": offset, "limit": limit_raw,
            "sort": sort, "curated": curated, "updated_at": updated_at,
        }),
    )
}

/// POST /api/reels/music/play — `{track_id}` records one play for the signed-in
/// account so popularity sorting reflects real listening.
#[handler]
async fn reels_music_play_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    let body: Value = req.parse_json().await.unwrap_or(json!({}));
    let account = if let Some(slug) = auth_slug(req, depot) {
        slug
    } else if is_loopback(req) {
        let raw = requested_device(req);
        if raw.is_empty() {
            "local".to_string()
        } else {
            // The body may name the account (the music page sends its device there).
            body.get("device")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or(raw)
        }
    } else {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    };
    let track_id = body
        .get("track_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if track_id.is_empty() || track_id.len() > 200 {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "track_id required"}),
        );
    }
    let reels_dir = engine.reels_dir().to_path_buf();
    match tokio::task::spawn_blocking(move || {
        crate::reels::music::record_play(&reels_dir, &account, &track_id)
    })
    .await
    {
        Ok(Ok(count)) => json_resp(res, StatusCode::OK, json!({"ok": true, "plays": count})),
        Ok(Err(e)) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e}),
        ),
        Err(e) => json_resp(
            res,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

/// GET/POST/DELETE /api/reels/music/playlists — the account's playlists.
/// GET returns `{playlists:[{id,name,count,tracks,track_ids}]}` resolved against
/// the catalogue; POST `{id?, name, track_ids}` creates/replaces; DELETE
/// `?id=<id>` removes one.
#[handler]
async fn reels_music_playlists_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    let account = if let Some(slug) = auth_slug(req, depot) {
        slug
    } else if is_loopback(req) {
        let raw = requested_device(req);
        if raw.is_empty() {
            "local".to_string()
        } else {
            raw
        }
    } else {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    };
    let reels_dir = engine.reels_dir().to_path_buf();
    let method = req.method().clone();
    if method == salvo::http::Method::DELETE {
        let id = req
            .uri()
            .query()
            .map(urllib::parse_query)
            .and_then(|q| q.get("id").cloned())
            .unwrap_or_default();
        if id.is_empty() {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": "id required"}),
            );
        }
        let removed = tokio::task::spawn_blocking(move || {
            crate::reels::music::delete_playlist(&reels_dir, &account, &id)
        })
        .await
        .unwrap_or(false);
        return json_resp(
            res,
            if removed {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            },
            json!({"ok": removed}),
        );
    }
    if method == salvo::http::Method::POST {
        let body: Value = req.parse_json().await.unwrap_or(json!({}));
        let id = body
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = body
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let track_ids: Vec<String> = body
            .get("track_ids")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        match tokio::task::spawn_blocking(move || {
            crate::reels::music::save_playlist(&reels_dir, &account, &id, &name, &track_ids)
        })
        .await
        {
            Ok(Ok(pl)) => {
                let tracks = resolve_playlist_tracks(st, engine, &pl.track_ids);
                return json_resp(
                    res,
                    StatusCode::OK,
                    json!({"ok": true, "playlist": {"id": pl.id, "name": pl.name, "count": tracks.len(), "tracks": tracks, "track_ids": pl.track_ids}}),
                );
            }
            Ok(Err(e)) => {
                let code = if e == "not found" {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::BAD_REQUEST
                };
                return json_resp(res, code, json!({"ok": false, "error": e}));
            }
            Err(e) => {
                return json_resp(
                    res,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({"ok": false, "error": e.to_string()}),
                )
            }
        }
    }
    // GET: list playlists, resolving track ids against the catalogue.
    let list = tokio::task::spawn_blocking(move || {
        crate::reels::music::list_playlists(&reels_dir, &account)
    })
    .await
    .unwrap_or_default();
    let out: Vec<Value> = list
        .into_iter()
        .map(|pl| {
            let tracks = resolve_playlist_tracks(st, engine, &pl.track_ids);
            json!({"id": pl.id, "name": pl.name, "count": tracks.len(), "tracks": tracks, "track_ids": pl.track_ids, "updated_at": pl.updated_at})
        })
        .collect();
    json_resp(res, StatusCode::OK, json!({"ok": true, "playlists": out}))
}

fn resolve_playlist_tracks(
    st: &AppState,
    engine: &Arc<crate::reels::ReelsEngine>,
    ids: &[String],
) -> Vec<Value> {
    if ids.is_empty() {
        return Vec::new();
    }
    let cfg = engine.config();
    if !cfg.allow_online_music {
        return Vec::new();
    }
    let assets = assets_dir_of(st, engine);
    let reels_dir = engine.reels_dir().to_path_buf();
    let tracks = crate::reels::music::load_catalogue(&assets, &reels_dir, &cfg);
    ids.iter()
        .filter_map(|id| tracks.iter().find(|t| t.id == *id))
        .map(|t| {
            json!({
                "id": t.id, "title": t.title, "artist": t.artist, "license": t.license,
                "url": t.url, "duration": t.duration, "tags": t.tags, "lang": t.lang,
                "quality": t.quality, "album": t.album, "popularity": t.popularity,
            })
        })
        .collect()
}

/// GET /api/reels/music/all.zip?lang= — every playable catalogue track (optionally
/// one language) as a single ZIP download. Each track is fetched into the cache once
/// (same download path as playback), so repeats are fast.
#[handler]
async fn reels_music_zip_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let cfg = engine.config();
    if !cfg.allow_online_music {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "online music disabled"}),
        );
    }
    let q = req
        .uri()
        .query()
        .map(urllib::parse_query)
        .unwrap_or_default();
    let lang = q
        .get("lang")
        .map(|l| l.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let query = q.get("q").cloned().unwrap_or_default();
    // The catalogue has thousands of tracks, so a "download all" ZIP is bounded:
    // `ids=a,b,c` names exact tracks; otherwise up to `limit` (default 25, max 100)
    // matches are picked, already-cached tracks first so repeats stay fast.
    let ids: Vec<String> = q
        .get("ids")
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .take(100)
                .collect()
        })
        .unwrap_or_default();
    let limit: usize = q
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(25)
        .clamp(1, 100);
    let assets = assets_dir_of(st, engine);
    let reels_dir = engine.reels_dir().to_path_buf();
    let audio_dir = reels_dir.join("audio");
    let cfg2 = cfg.clone();
    let lang_for_zip = lang.clone();
    let query_for_zip = query.clone();
    let ids_for_zip = ids.clone();
    let built = tokio::task::spawn_blocking(move || -> Result<std::path::PathBuf, String> {
        let all = crate::reels::music::load_catalogue(&assets, &reels_dir, &cfg2);
        let mut tracks: Vec<crate::reels::music::Track> = if !ids_for_zip.is_empty() {
            ids_for_zip
                .iter()
                .filter_map(|id| all.iter().find(|t| t.id == *id).cloned())
                .collect()
        } else {
            let lang_opt = (!lang_for_zip.is_empty()).then_some(lang_for_zip.as_str());
            let q_opt = (!query_for_zip.trim().is_empty()).then_some(query_for_zip.as_str());
            let mut matched = crate::reels::music::filter_tracks(&all, q_opt, lang_opt);
            // Cached tracks go first so a repeated ZIP never waits on the network.
            matched.sort_by_key(|t| crate::reels::music::cached_for(t, &audio_dir).is_none());
            matched.truncate(limit);
            matched
        };
        tracks.truncate(if ids_for_zip.is_empty() { limit } else { 100 });
        if tracks.is_empty() {
            return Err("no tracks".into());
        }
        let zip_path = audio_dir.join(format!(
            ".zip-{}-{}.zip",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&audio_dir).map_err(|e| e.to_string())?;
        let file = std::fs::File::create(&zip_path).map_err(|e| e.to_string())?;
        let mut zw = zip::ZipWriter::new(std::io::BufWriter::new(file));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let mut used = std::collections::HashSet::new();
        let mut added = 0usize;
        let mut last_err = String::new();
        for track in &tracks {
            let path = match crate::reels::music::cached_for(track, &audio_dir) {
                Some((_, sha_file)) => audio_dir.join(sha_file),
                None => match crate::reels::music::ensure_downloaded(track, &audio_dir) {
                    Ok((_, sha_file)) => audio_dir.join(sha_file),
                    Err(e) => {
                        eprintln!("reels: skipping track {} for zip: {e}", track.id);
                        last_err = e;
                        continue;
                    }
                },
            };
            let Ok(mut f) = std::fs::File::open(&path) else {
                continue;
            };
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_else(|| "mp3".into());
            let stem = crate::reels::music::friendly_name(track, &format!("x.{ext}"));
            let stem = stem.trim_end_matches(&format!(".{ext}")).to_string();
            let mut name = format!("{stem}.{ext}");
            let mut n = 2;
            while !used.insert(name.to_ascii_lowercase()) {
                name = format!("{stem} ({n}).{ext}");
                n += 1;
            }
            zw.start_file(&name, opts).map_err(|e| e.to_string())?;
            std::io::copy(&mut f, &mut zw).map_err(|e| e.to_string())?;
            added += 1;
        }
        if added == 0 {
            let _ = std::fs::remove_file(&zip_path);
            return Err(if last_err.is_empty() {
                "no tracks could be downloaded".into()
            } else {
                last_err
            });
        }
        use std::io::Write;
        let mut out = zw.finish().map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        Ok(zip_path)
    })
    .await;
    let zip_path = match built {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            return json_resp(
                res,
                StatusCode::BAD_GATEWAY,
                json!({"ok": false, "error": e}),
            )
        }
        Err(e) => {
            return json_resp(
                res,
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"ok": false, "error": e.to_string()}),
            )
        }
    };
    let mut nf = match salvo::fs::NamedFile::builder(&zip_path).build().await {
        Ok(n) => n,
        Err(_) => {
            let _ = std::fs::remove_file(&zip_path);
            return json_resp(
                res,
                StatusCode::NOT_FOUND,
                json!({"ok": false, "error": "not found"}),
            );
        }
    };
    // Open handle keeps the file readable after unlinking the temp path; remove
    // it after send() finishes so the archive isn't left on disk.
    let _ = std::fs::remove_file(&zip_path);
    if let Ok(mt) = "application/zip".parse::<salvo::http::mime::Mime>() {
        nf.set_content_type(mt);
    }
    let fname = if lang.is_empty() || lang == "all" {
        "photosync-music.zip".to_string()
    } else {
        format!("photosync-music-{lang}.zip")
    };
    if let Ok(d) = HeaderValue::from_str(&format!("attachment; filename=\"{fname}\"")) {
        nf.set_content_disposition(d);
    }
    nf.send(req.headers(), res).await;
}

/// GET /api/reels/music/{track_id}?download=1 — the Music player's playable URL
/// for a catalogue track: the server downloads it once into `<reels>/audio/`
/// (SHA-256 named, ≤ 15 MB) and streams it with Range/206 support.
#[handler]
async fn reels_music_track_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    let track_id = req.param::<String>("id").unwrap_or_default();
    let cfg = engine.config();
    if !cfg.allow_online_music {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "online music disabled"}),
        );
    }
    let assets = assets_dir_of(st, engine);
    let reels_dir = engine.reels_dir().to_path_buf();
    let cfg2 = cfg.clone();
    let tracks = match tokio::task::spawn_blocking(move || {
        crate::reels::music::load_catalogue(&assets, &reels_dir, &cfg2)
    })
    .await
    {
        Ok(t) => t,
        Err(e) => {
            return json_resp(
                res,
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"ok": false, "error": e.to_string()}),
            )
        }
    };
    let Some(track) = tracks.into_iter().find(|t| t.id == track_id) else {
        return json_resp(
            res,
            StatusCode::NOT_FOUND,
            json!({"ok": false, "error": "unknown track"}),
        );
    };
    let download = req
        .uri()
        .query()
        .map(|q| q.split('&').any(|kv| kv == "download=1"))
        .unwrap_or(false);
    let audio_dir = engine.reels_dir().join("audio");
    // Cache hit: serve the stored copy straight away.
    if let Some((_sha, sha_file)) = crate::reels::music::cached_for(&track, &audio_dir) {
        let path = audio_dir.join(&sha_file);
        let mime = mime_for_name(&sha_file);
        let served = if download {
            let mut nf = match salvo::fs::NamedFile::builder(&path).build().await {
                Ok(n) => n,
                Err(_) => {
                    return json_resp(
                        res,
                        StatusCode::NOT_FOUND,
                        json!({"ok": false, "error": "not found"}),
                    )
                }
            };
            if let Ok(ct) = mime.parse::<salvo::http::mime::Mime>() {
                nf.set_content_type(ct);
            }
            let dl_name = crate::reels::music::friendly_name(&track, &sha_file);
            if let Ok(d) = HeaderValue::from_str(&format!(
                "attachment; filename=\"{}\"",
                dl_name.replace('"', "_")
            )) {
                nf.set_content_disposition(d);
            }
            nf.send(req.headers(), res).await;
            true
        } else {
            serve_media_file(req, res, &path, mime).await
        };
        if !served {
            json_resp(
                res,
                StatusCode::NOT_FOUND,
                json!({"ok": false, "error": "not found"}),
            );
        }
        return;
    }
    // Cache miss: stream from the upstream URL now (so playback starts at once and
    // slow archive.org nodes don't stall the response), tee the bytes into the
    // cache, and record audio.json when the stream completes.
    let (url, name) = match crate::reels::music::source_target(&track) {
        Ok(x) => x,
        Err(e) => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": e}),
            )
        }
    };
    let client = match reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return json_resp(
                res,
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"ok": false, "error": e.to_string()}),
            )
        }
    };
    let mut up = client.get(&url).header(
        "user-agent",
        "PhotoSync/0.1 (https://github.com/anujvns2007/fileserver)",
    );
    if let Some(range) = req.headers().get("range").and_then(|v| v.to_str().ok()) {
        up = up.header("range", range);
    }
    let resp = match up.send().await {
        Ok(r) => r,
        Err(e) => {
            return json_resp(
                res,
                StatusCode::BAD_GATEWAY,
                json!({"ok": false, "error": format!("download failed: {e}")}),
            )
        }
    };
    let status = resp.status();
    if !(status.is_success() || status == reqwest::StatusCode::PARTIAL_CONTENT) {
        return json_resp(
            res,
            StatusCode::BAD_GATEWAY,
            json!({"ok": false, "error": format!("download failed: HTTP {status}")}),
        );
    }
    const MAX_TRACK_BYTES: u64 = 15 * 1024 * 1024;
    if resp.content_length().is_some_and(|n| n > MAX_TRACK_BYTES) {
        return json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": "track too large (limit 15 MB)"}),
        );
    }
    let partial = status == reqwest::StatusCode::PARTIAL_CONTENT;
    // Body length of THIS response: upstream content-length (Range-aware).
    let body_len = resp.content_length();
    let upstream_ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_string());
    // A dead catalogue link often still answers 200 with an HTML error page:
    // refuse anything that is not audio so the player shows an error, not noise.
    let audio_ct = upstream_ct
        .as_deref()
        .map(|ct| ct.starts_with("audio/") || ct == "application/ogg" || ct == "video/ogg")
        .unwrap_or(false);
    if !audio_ct && mime_for_name(&name) == "application/octet-stream" {
        return json_resp(
            res,
            StatusCode::BAD_GATEWAY,
            json!({"ok": false, "error": "download failed: upstream did not return audio"}),
        );
    }
    // The whole body is being relayed (not a slice), so it is safe to cache:
    // covers both a 200 and a 206 for the full `bytes=0-` range browsers send.
    let full_body = !partial
        || resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|cr| cr.strip_prefix("bytes "))
            .and_then(|spec| spec.split('/').next())
            .and_then(|span| span.split_once('-'))
            .is_some_and(|(a, b)| {
                a.trim() == "0"
                    && b.trim()
                        .parse::<u64>()
                        .ok()
                        .zip(body_len)
                        .is_some_and(|(end, len)| end + 1 == len)
            });
    cors(res);
    res.status_code(if partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    });
    if let Some(cr) = resp.headers().get("content-range") {
        res.headers_mut().insert("content-range", cr.clone());
    }
    let mime = upstream_ct
        .as_deref()
        .unwrap_or_else(|| mime_for_name(&name));
    if let Ok(mt) = mime.parse::<salvo::http::mime::Mime>() {
        res.headers_mut().insert(
            "content-type",
            HeaderValue::from_str(mt.as_ref())
                .unwrap_or(HeaderValue::from_static("application/octet-stream")),
        );
    }
    res.headers_mut()
        .insert("accept-ranges", HeaderValue::from_static("bytes"));
    if let Some(t) = body_len {
        if let Ok(v) = HeaderValue::from_str(&t.to_string()) {
            res.headers_mut().insert("content-length", v);
        }
    }
    if download {
        let dl_name = crate::reels::music::friendly_name(&track, &name);
        if let Ok(d) = HeaderValue::from_str(&format!(
            "attachment; filename=\"{}\"",
            dl_name.replace('"', "_")
        )) {
            res.headers_mut().insert("content-disposition", d);
        }
    }
    let mut tx = res.channel();
    // Only cache a full stream: a Range response is a fragment.
    let cache_this = full_body;
    let track_for_cache = track.clone();
    let audio_dir_for_cache = audio_dir.clone();
    let name_for_cache = name.clone();
    tokio::spawn(async move {
        use futures_util::StreamExt;
        let mut stream = resp.bytes_stream();
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        let mut cached: Vec<u8> = Vec::new();
        let mut too_large = false;
        let mut clean_end = false;
        let mut client_ok = true;
        loop {
            match stream.next().await {
                Some(Ok(chunk)) => {
                    if cache_this {
                        if cached.len() as u64 + chunk.len() as u64 > MAX_TRACK_BYTES {
                            too_large = true;
                            break;
                        }
                        hasher.update(&chunk);
                        cached.extend_from_slice(&chunk);
                    }
                    // The player may pause/seek/close mid-stream: keep pulling from
                    // upstream so the cache still completes.
                    if client_ok && tx.send_data(chunk).await.is_err() {
                        client_ok = false;
                    }
                }
                Some(Err(_)) => break,
                None => {
                    clean_end = true;
                    break;
                }
            }
        }
        tx.close();
        // Only record a complete download: an aborted/truncated upstream stream
        // must never end up in audio.json as a playable cached track.
        let complete = clean_end
            && !too_large
            && !cached.is_empty()
            && body_len
                .map(|len| cached.len() as u64 == len)
                .unwrap_or(true);
        if cache_this && complete {
            let digest = format!("{:x}", hasher.finalize());
            let sha_file = format!("{}_{}", &digest[..12], name_for_cache);
            let tmp =
                audio_dir_for_cache.join(format!(".tmp-{}-{}", std::process::id(), &digest[..12]));
            if std::fs::create_dir_all(&audio_dir_for_cache).is_ok()
                && std::fs::write(&tmp, &cached).is_ok()
                && std::fs::rename(&tmp, audio_dir_for_cache.join(&sha_file)).is_ok()
            {
                let _ = crate::reels::music::record_downloaded(
                    &track_for_cache,
                    &audio_dir_for_cache,
                    &digest,
                    &sha_file,
                );
            }
        }
    });
}

#[handler]
async fn reels_status_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    if auth_slug(req, depot).is_none() && !is_loopback(req) {
        return auth_err(res, (StatusCode::UNAUTHORIZED, "login required"));
    }
    match reels_engine(st) {
        Some(e) => json_resp(res, StatusCode::OK, e.status()),
        None => reels_disabled(res),
    }
}

#[handler]
async fn reels_config_get_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "loopback only"}),
        );
    }
    json_resp(
        res,
        StatusCode::OK,
        json!({"ok": true, "config": engine.config()}),
    )
}

#[handler]
async fn reels_config_post_handler(req: &mut Request, depot: &mut Depot, res: &mut Response) {
    let st = state(depot);
    let Some(engine) = reels_engine(st) else {
        return reels_disabled(res);
    };
    if !is_loopback(req) {
        return json_resp(
            res,
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "loopback only"}),
        );
    }
    // Partial update: keys present in the request overlay the current config so
    // untouched fields (music_sources, export_mp4_auto, …) are preserved.
    let body: Value = match req.parse_json::<Value>().await {
        Ok(v) if v.is_object() => v,
        Ok(_) => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": "config must be a JSON object"}),
            )
        }
        Err(e) => {
            return json_resp(
                res,
                StatusCode::BAD_REQUEST,
                json!({"ok": false, "error": format!("invalid json: {e}")}),
            )
        }
    };
    let mut merged = serde_json::to_value(engine.config()).unwrap_or_else(|_| json!({}));
    if let (Some(base), Some(patch)) = (merged.as_object_mut(), body.as_object()) {
        for (k, v) in patch {
            base.insert(k.clone(), v.clone());
        }
    }
    match serde_json::from_value::<crate::reels::ReelsConfig>(merged) {
        Ok(cfg) => {
            engine.set_config(cfg.normalized());
            json_resp(
                res,
                StatusCode::OK,
                json!({"ok": true, "config": engine.config()}),
            )
        }
        Err(e) => json_resp(
            res,
            StatusCode::BAD_REQUEST,
            json!({"ok": false, "error": format!("bad config: {e}")}),
        ),
    }
}
