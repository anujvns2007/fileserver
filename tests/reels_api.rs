//! Integration tests for the /api/reels endpoints (plain HTTP server, temp dest).

use fileserver::transport::http_request;
use http::Method;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Server {
    child: Child,
    port: u16,
    dest: PathBuf,
    cleanup: bool,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if self.cleanup {
            let _ = std::fs::remove_dir_all(&self.dest);
        }
    }
}

impl Server {
    /// Stop the server and hand back its dest (not removed) for a restart.
    fn halt(&mut self) -> PathBuf {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.cleanup = false;
        std::mem::take(&mut self.dest)
    }
}

fn free_port() -> u16 {
    let s = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    s.local_addr().unwrap().port()
}

async fn start_server_in(dest: PathBuf, extra: &[&str]) -> Server {
    let port = free_port();
    let bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/fileserver");
    let mut args: Vec<String> = vec![
        "--http".into(),
        "--port".into(),
        port.to_string(),
        "--dest".into(),
        dest.to_str().unwrap().into(),
        "--no-search".into(),
    ];
    args.extend(extra.iter().map(|s| s.to_string()));
    let child = Command::new(bin)
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn fileserver");
    for _ in 0..80 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    Server {
        child,
        port,
        dest,
        cleanup: true,
    }
}

async fn start_server(extra: &[&str]) -> Server {
    let port = free_port();
    let dest = std::env::temp_dir().join(format!("fs-reels-it-{}-{}", std::process::id(), port));
    let _ = std::fs::remove_dir_all(&dest);
    start_server_in(dest, extra).await
}

async fn req(
    port: u16,
    method: Method,
    path: &str,
    headers: Vec<(&str, String)>,
    body: Vec<u8>,
) -> (u16, serde_json::Value) {
    let addr: SocketAddr = format!("127.0.0.1:{}", port).parse().unwrap();
    let (status, _, bytes) = http_request(addr, method, path, headers, body)
        .await
        .unwrap();
    let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, v)
}

async fn post_json(port: u16, path: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
    req(
        port,
        Method::POST,
        path,
        vec![("content-type", "application/json".into())],
        body.to_string().into_bytes(),
    )
    .await
}

async fn register(port: u16, user: &str) -> String {
    let body = serde_json::json!({"username": user, "password": "secret"}).to_string();
    let (s, v) = req(
        port,
        Method::POST,
        "/api/register",
        vec![("content-type", "application/json".into())],
        body.into_bytes(),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    v["slug"].as_str().unwrap().to_string()
}

fn multipart(field_name: &str, filename: &str, content_type: &str, data: &[u8]) -> Vec<u8> {
    let boundary = "----fsreelsboundary";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{field_name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n").as_bytes());
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

async fn upload(
    port: u16,
    device: &str,
    name: &str,
    content_type: &str,
    data: &[u8],
) -> serde_json::Value {
    let body = multipart("file", name, content_type, data);
    let (s, v) = req(
        port,
        Method::POST,
        "/api/upload",
        vec![
            (
                "content-type",
                "multipart/form-data; boundary=----fsreelsboundary".to_string(),
            ),
            ("x-device", device.to_string()),
        ],
        body,
    )
    .await;
    assert_eq!(s, 200, "upload failed: {v}");
    v
}

fn ffmpeg_present() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

async fn upload_four_photos(port: u16, device: &str) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for i in 0..4 {
        // Distinct byte content per file so they are not duplicate sightings.
        let mut data = vec![0xFFu8, 0xD8, 0xFF, 0xE0];
        data.extend_from_slice(format!("reels-test-jpeg-{i}").as_bytes());
        data.extend_from_slice(&[0xFF, 0xD9]);
        out.push(upload(port, device, &format!("p{i}.jpg"), "image/jpeg", &data).await);
    }
    out
}

#[tokio::test]
async fn reels_list_detail_remove_restore_and_music() {
    let s = start_server(&[]).await;
    let slug = register(s.port, "reelsu").await;
    // Uploaded audio is not media, so it never enters reels; upload it first so no
    // later upload wakes the worker to regenerate after the bin delete below.
    let mp3 = b"ID3-reels-test-mp3-bytes-0123456789".to_vec();
    let up_audio = upload(s.port, "reelsu", "song.mp3", "audio/mpeg", &mp3).await;
    let audio_hash = up_audio["hash"].as_str().unwrap().to_string();
    upload_four_photos(s.port, "reelsu").await;

    let (code, v) = post_json(s.port, "/api/reels/generate", serde_json::json!({})).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["generated"], 1, "{v}");

    let (code, v) = req(s.port, Method::GET, "/api/reels?all=1", vec![], vec![]).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["count"], 1, "{v}");
    let reels = v["reels"].as_array().unwrap();
    assert_eq!(reels.len(), 1);
    let id = reels[0]["id"].as_str().unwrap().to_string();
    assert_eq!(reels[0]["date"], fileserver::reels::local_today());
    let list_items = reels[0]["items"].as_array().unwrap();
    assert_eq!(list_items.len(), 4, "{v}");
    assert!(reels[0]["cover"]["stored_as"].is_string(), "{v}");
    for it in list_items {
        assert!(
            it["url"].as_str().unwrap().starts_with("/api/download/"),
            "{it}"
        );
        assert!(it["url"].as_str().unwrap().contains("inline=1"), "{it}");
    }

    // Detail: items carry urls; mp4 not ready yet.
    let (code, v) = req(
        s.port,
        Method::GET,
        &format!("/api/reels/{id}?device={slug}"),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let items = v["reel"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 4, "{v}");
    for it in items {
        let url = it["url"].as_str().unwrap();
        assert!(
            url.starts_with(&format!(
                "/api/download/{}",
                it["stored_as"].as_str().unwrap()
            )),
            "{it}"
        );
        assert!(
            url.contains(&format!("device={}", it["device"].as_str().unwrap())),
            "{it}"
        );
    }
    let (code, v) = req(
        s.port,
        Method::GET,
        &format!("/api/reels/{id}/mp4"),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 404, "{v}");
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"], "mp4 not ready");
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/reels/does-not-exist",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 404, "{v}");
    assert_eq!(v["error"], "not found");

    // Delete one file to bin -> the reel no longer serves it.
    let gone = items[0].clone();
    let gone_stored = gone["stored_as"].as_str().unwrap().to_string();
    let (code, v) = req(
        s.port,
        Method::DELETE,
        &format!("/api/files/{}?device={slug}", gone_stored),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let (_, v) = req(
        s.port,
        Method::GET,
        &format!("/api/reels/{id}"),
        vec![],
        vec![],
    )
    .await;
    let items = v["reel"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{v}");
    assert!(items
        .iter()
        .all(|it| it["stored_as"] != gone_stored.as_str()));

    // Remove one item from the reel, then restore it.
    let victim = items[0].clone();
    let body = serde_json::json!({"device": victim["device"], "stored_as": victim["stored_as"]});
    let (code, v) = post_json(s.port, &format!("/api/reels/{id}/remove"), body).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    let items = v["reel"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{v}");
    assert!(items
        .iter()
        .all(|it| it["stored_as"] != victim["stored_as"]));
    let (_, v) = req(
        s.port,
        Method::GET,
        &format!("/api/reels/{id}"),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(v["reel"]["items"].as_array().unwrap().len(), 2, "{v}");

    let body = serde_json::json!({
        "device": victim["device"], "stored_as": victim["stored_as"], "item": victim
    });
    let (code, v) = post_json(s.port, &format!("/api/reels/{id}/restore"), body).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    let items = v["reel"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{v}");
    assert!(
        items
            .iter()
            .any(|it| it["stored_as"] == victim["stored_as"]),
        "{v}"
    );

    // Save records the event (fire-and-forget).
    let body = serde_json::json!({
        "device": victim["device"], "stored_as": victim["stored_as"], "hash": "abc123"
    });
    let (code, v) = post_json(s.port, &format!("/api/reels/{id}/save"), body).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true);

    // "No music" clears audio.
    let (code, v) = post_json(
        s.port,
        &format!("/api/reels/{id}/audio"),
        serde_json::json!({"source": "none"}),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert!(v["reel"]["audio"].is_null(), "{v}");
    assert!(v["reel"]["audio_url"].is_null(), "{v}");

    // Music picker: the uploaded audio is listed; suggested is a list (the bundled
    // catalogue has no live urls yet).
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/reels/music?mood=happy",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    let uploaded = v["uploaded"].as_array().unwrap();
    assert_eq!(uploaded.len(), 1, "{v}");
    assert_eq!(uploaded[0]["name"], "song.mp3", "{v}");
    assert_eq!(uploaded[0]["sha"], audio_hash.as_str(), "{v}");
    assert!(v["suggested"].is_array(), "{v}");
    // Unknown audio / unknown track are rejected.
    let (code, _) = post_json(
        s.port,
        &format!("/api/reels/{id}/audio"),
        serde_json::json!({"source": "library", "sha": "nope"}),
    )
    .await;
    assert_eq!(code, 404);
    let (code, v) = post_json(
        s.port,
        &format!("/api/reels/{id}/audio"),
        serde_json::json!({"source": "online", "track_id": "nope"}),
    )
    .await;
    assert_eq!(code, 404, "{v}");
    assert_eq!(v["error"], "unknown track");

    // Pick the uploaded audio and serve it (with Range).
    let (code, v) = post_json(
        s.port,
        &format!("/api/reels/{id}/audio"),
        serde_json::json!({"source": "library", "sha": audio_hash}),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["reel"]["audio"]["source"], "library", "{v}");
    assert_eq!(v["reel"]["audio"]["sha"], audio_hash.as_str(), "{v}");
    assert_eq!(
        v["reel"]["audio_url"],
        format!("/api/reels/{id}/audio"),
        "{v}"
    );
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    let (code, hdrs, body) = http_request(
        addr,
        Method::GET,
        &format!("/api/reels/{id}/audio"),
        vec![("range", "bytes=4-9".to_string())],
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(code, 206);
    assert_eq!(body, b"reels-");
    assert_eq!(
        hdrs.get("content-range").unwrap().to_str().unwrap(),
        format!("bytes 4-9/{}", mp3.len())
    );
    assert_eq!(
        hdrs.get("content-type").unwrap().to_str().unwrap(),
        "audio/mpeg"
    );

    // A device filter narrows to that account's items.
    let (_, v) = req(
        s.port,
        Method::GET,
        &format!("/api/reels/{id}?device={slug}"),
        vec![],
        vec![],
    )
    .await;
    assert!(v["reel"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|it| it["device"] == slug.as_str()));
    let (code, v) = req(
        s.port,
        Method::GET,
        &format!("/api/reels/{id}?device=nobody"),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 404, "{v}");
    // 416 for an unsatisfiable Range on the audio GET (shared serve_media_file).
    for bad in ["bytes=99999-", "bytes=-0", "bytes=9-4"] {
        let (code, _, _) = http_request(
            addr,
            Method::GET,
            &format!("/api/reels/{id}/audio"),
            vec![("range", bad.to_string())],
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(code, 416, "range {bad}");
    }
    // Malformed restore item is rejected instead of silently clearing memory.
    let (code, v) = post_json(
        s.port,
        &format!("/api/reels/{id}/restore"),
        serde_json::json!({"device": slug, "stored_as": "x", "item": 42}),
    )
    .await;
    assert_eq!(code, 400, "{v}");
    assert_eq!(v["error"], "invalid item");

    // Export: without ffmpeg it fails with the clear error; with ffmpeg it starts.
    let (code, v) = post_json(
        s.port,
        &format!("/api/reels/{id}/export"),
        serde_json::json!({}),
    )
    .await;
    if ffmpeg_present() {
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["status"], "rendering", "{v}");
    } else {
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["error"], "ffmpeg not installed", "{v}");
        assert_eq!(code, 400, "{v}");
    }

    // Status.
    let (code, v) = req(s.port, Method::GET, "/api/reels/status", vec![], vec![]).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["enabled"], true, "{v}");
    assert_eq!(v["reels_today"], 1, "{v}");
    assert_eq!(v["ffmpeg"], ffmpeg_present(), "{v}");

    // Admin config: readable and writable from loopback.
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/admin/reels/config",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["config"]["per_day"], 3, "{v}");
    // Disable reels in the same update so the worker does not regenerate (the
    // bin delete left only 3 live photos, which would drop today's reel).
    let (code, v) = post_json(
        s.port,
        "/api/admin/reels/config",
        serde_json::json!({"per_day": 2, "music_sources": ["https://example.test/c.json"], "allow_online_music": false, "enabled": false}),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["config"]["per_day"], 2, "{v}");
    assert_eq!(v["config"]["allow_online_music"], false, "{v}");
    assert_eq!(v["config"]["enabled"], false, "{v}");
    // Partial update keeps untouched fields (music_sources, enabled stay).
    let (code, v) = post_json(
        s.port,
        "/api/admin/reels/config",
        serde_json::json!({"export_mp4_auto": true}),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["config"]["export_mp4_auto"], true, "{v}");
    assert_eq!(v["config"]["per_day"], 2, "{v}");
    assert_eq!(v["config"]["enabled"], false, "{v}");
    assert_eq!(
        v["config"]["music_sources"][0], "https://example.test/c.json",
        "{v}"
    );
    assert_eq!(v["config"]["allow_online_music"], false, "{v}");
    // Malformed JSON or non-object bodies are rejected and change nothing.
    let (code, v) = req(
        s.port,
        Method::POST,
        "/api/admin/reels/config",
        vec![("content-type", "application/json".into())],
        b"{not json".to_vec(),
    )
    .await;
    assert_eq!(code, 400, "{v}");
    assert_eq!(v["ok"], false, "{v}");
    let (code, v) = post_json(s.port, "/api/admin/reels/config", serde_json::json!([1, 2])).await;
    assert_eq!(code, 400, "{v}");
    let (_, v) = req(
        s.port,
        Method::GET,
        "/api/admin/reels/config",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(v["config"]["per_day"], 2, "{v}");
    assert_eq!(v["config"]["enabled"], false, "{v}");
    assert_eq!(v["config"]["export_mp4_auto"], true, "{v}");
    assert_eq!(
        v["config"]["music_sources"][0], "https://example.test/c.json",
        "{v}"
    );

    // With online music disabled, picking an online track is refused.
    let (code, v) = post_json(
        s.port,
        &format!("/api/reels/{id}/audio"),
        serde_json::json!({"source": "online", "track_id": "anything"}),
    )
    .await;
    assert_eq!(code, 400, "{v}");
    assert_eq!(v["error"], "online music disabled");
}

#[tokio::test]
async fn music_page_is_served_with_player_and_thumbnails() {
    let s = start_server(&[]).await;
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    let (code, hdrs, body) =
        fileserver::transport::http_request(addr, Method::GET, "/music", vec![], vec![])
            .await
            .unwrap();
    assert_eq!(code, 200, "{hdrs:?}");
    let ct = hdrs
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.starts_with("text/html"), "content-type {ct}");
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("npPlay"), "music page needs the play control");
    assert!(
        html.contains("/api/reels/music/"),
        "music page plays via the track API"
    );
    assert!(html.contains("coverSvg"), "music page renders thumbnails");
    assert!(html.contains("all.zip"), "music page offers download-all");
    assert!(
        html.contains("npShuffle") && html.contains("npRepeat"),
        "player has shuffle/repeat"
    );
    assert!(
        html.contains("playlistBar") && html.contains("sortChips"),
        "playlists and sort"
    );
    // The Back to Photo Sync link is in the top navigation, not at the bottom.
    let player = html.find("id=\"playerCard\"").expect("music page player");
    let back = html.find("href=\"/\"").expect("back link");
    assert!(back < player, "back link must be in the top navigation");
    assert!(
        !html.contains("← Back to Photo Sync"),
        "old bottom back link should be gone"
    );
    // The phone page now links to the separate music page instead of embedding the player.
    let (code, _, phone) =
        fileserver::transport::http_request(addr, Method::GET, "/", vec![], vec![])
            .await
            .unwrap();
    assert_eq!(code, 200);
    let phone_html = String::from_utf8_lossy(&phone);
    assert!(
        phone_html.contains("href=\"/music\""),
        "phone page must link to /music"
    );
    assert!(
        !phone_html.contains("musicPlayer"),
        "inline player code should be gone from the phone page"
    );
}

#[tokio::test]
async fn music_all_zip_bundles_every_catalogue_track() {
    let stub = spawn_music_stub();
    let s = start_server(&[]).await;
    register(s.port, "zipu").await;
    let (code, v) = post_json(
        s.port,
        "/api/admin/reels/config",
        serde_json::json!({"allow_online_music": true, "music_sources": [format!("{stub}/cat.json")]}),
    )
    .await;
    assert_eq!(code, 200, "{v}");

    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    // Explicit track ids: the zip carries exactly those tracks.
    let (code, hdrs, body) = fileserver::transport::http_request(
        addr,
        Method::GET,
        "/api/reels/music/all.zip?ids=stub-bhojpuri",
        vec![],
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(code, 200, "{hdrs:?}");
    assert_eq!(
        hdrs.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    let disp = hdrs
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(disp.starts_with("attachment"), "{disp}");
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(body)).expect("valid zip");
    let names: Vec<String> = (0..archive.len())
        .map(|i| archive.by_index(i).unwrap().name().to_string())
        .collect();
    assert_eq!(names, vec!["Stub Bhojpuri Song - Tester.mp3"], "{names:?}");
    // Read the stub entry back: its content matches the stub payload.
    let mut entry = archive.by_name("Stub Bhojpuri Song - Tester.mp3").unwrap();
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut entry, &mut data).unwrap();
    assert_eq!(data.len(), 8000);
    // A filtered ZIP is bounded by `limit` even for a large catalogue; the
    // `q=` filter keeps this test on the local stub (no archive.org downloads).
    let (code, _, body) = fileserver::transport::http_request(
        addr,
        Method::GET,
        "/api/reels/music/all.zip?q=stub&limit=1",
        vec![],
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(code, 200);
    let archive = zip::ZipArchive::new(std::io::Cursor::new(body)).expect("valid zip");
    assert_eq!(archive.len(), 1, "limit=1 must bound the zip");
    // The zip is a temp archive: nothing left behind in the audio dir.
    let leftovers: Vec<_> = std::fs::read_dir(s.dest.join("reels").join("audio"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".zip-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "zip temp file left behind: {leftovers:?}"
    );
}

#[tokio::test]
async fn reels_outside_30_day_window_are_not_served() {
    let mut s = start_server(&[]).await;
    register(s.port, "winu").await;
    upload_four_photos(s.port, "winu").await;
    let (code, v) = post_json(s.port, "/api/reels/generate", serde_json::json!({})).await;
    assert_eq!(code, 200, "{v}");
    let today = fileserver::reels::local_today();
    let d = |days_ago: i64| {
        chrono::NaiveDate::parse_from_str(&today, "%Y-%m-%d").unwrap()
            - chrono::Duration::days(days_ago)
    };
    let old_date = d(60).format("%Y-%m-%d").to_string();
    let recent_date = d(10).format("%Y-%m-%d").to_string();
    // Seed an expired reel and an in-window (not today) reel into the store.
    let dest = s.halt();
    let idx_path = dest.join("reels").join("index.json");
    let mut idx: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(&idx_path).unwrap()).unwrap();
    let today_id = idx[0]["id"].as_str().unwrap().to_string();
    let mut old = idx[0].clone();
    old["id"] = serde_json::json!(format!("{old_date}-day"));
    old["date"] = serde_json::json!(old_date);
    let mut recent = idx[0].clone();
    recent["id"] = serde_json::json!(format!("{recent_date}-day"));
    recent["date"] = serde_json::json!(recent_date);
    idx.push(old);
    idx.push(recent);
    std::fs::write(&idx_path, serde_json::to_string(&idx).unwrap()).unwrap();
    let s = start_server_in(dest, &[]).await;

    let (code, v) = req(s.port, Method::GET, "/api/reels?all=1", vec![], vec![]).await;
    assert_eq!(code, 200, "{v}");
    let ids: Vec<&str> = v["reels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&today_id.as_str()), "{ids:?}");
    assert!(
        ids.contains(&format!("{recent_date}-day").as_str()),
        "{ids:?}"
    );
    assert!(
        !ids.contains(&format!("{old_date}-day").as_str()),
        "{ids:?}"
    );
    let old_id = format!("{old_date}-day");
    for path in [
        format!("/api/reels/{old_id}"),
        format!("/api/reels/{old_id}/mp4"),
        format!("/api/reels/{old_id}/audio"),
    ] {
        let (code, v) = req(s.port, Method::GET, &path, vec![], vec![]).await;
        assert_eq!(code, 404, "{path}: {v}");
    }
    let (code, v) = req(
        s.port,
        Method::GET,
        &format!("/api/reels/{recent_date}-day"),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
}

#[tokio::test]
async fn music_uploaded_is_filtered_by_device() {
    let s = start_server(&[]).await;
    let a = register(s.port, "alpha").await;
    let b = register(s.port, "beta").await;
    upload(
        s.port,
        "alpha",
        "songA.mp3",
        "audio/mpeg",
        b"ID3-alpha-song",
    )
    .await;
    upload(s.port, "beta", "songB.mp3", "audio/mpeg", b"ID3-beta-song").await;

    let (code, v) = req(s.port, Method::GET, "/api/reels/music", vec![], vec![]).await;
    assert_eq!(code, 200, "{v}");
    let mut names: Vec<&str> = v["uploaded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, vec!["songA.mp3", "songB.mp3"], "{v}");

    let (code, v) = req(
        s.port,
        Method::GET,
        &format!("/api/reels/music?device={a}"),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let uploaded = v["uploaded"].as_array().unwrap();
    assert_eq!(uploaded.len(), 1, "{v}");
    assert_eq!(uploaded[0]["name"], "songA.mp3", "{v}");
    assert_eq!(uploaded[0]["device"], a.as_str(), "{v}");

    let (code, v) = req(
        s.port,
        Method::GET,
        &format!("/api/reels/music?device={b}"),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let uploaded = v["uploaded"].as_array().unwrap();
    assert_eq!(uploaded.len(), 1, "{v}");
    assert_eq!(uploaded[0]["name"], "songB.mp3", "{v}");

    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/reels/music?device=nobody",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["uploaded"].as_array().unwrap().len(), 0, "{v}");
}

#[tokio::test]
async fn item_urls_are_percent_encoded_and_downloadable() {
    let s = start_server(&[]).await;
    register(s.port, "encu").await;
    let mut bytes: Vec<(String, Vec<u8>)> = Vec::new();
    for (i, name) in ["p0.jpg", "p1.jpg", "p2.jpg", "p#3%20.jpg"]
        .iter()
        .enumerate()
    {
        let mut data = vec![0xFFu8, 0xD8, 0xFF, 0xE0];
        data.extend_from_slice(format!("enc-{i}").as_bytes());
        data.extend_from_slice(&[0xFF, 0xD9]);
        upload(s.port, "encu", name, "image/jpeg", &data).await;
        bytes.push((name.to_string(), data));
    }
    let (code, v) = post_json(s.port, "/api/reels/generate", serde_json::json!({})).await;
    assert_eq!(code, 200, "{v}");
    let (_, v) = req(s.port, Method::GET, "/api/reels?all=1", vec![], vec![]).await;
    let items = v["reels"][0]["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 4, "{v}");
    let special = items
        .iter()
        .find(|it| it["name"] == "p#3%20.jpg")
        .unwrap_or_else(|| panic!("special item missing: {items:?}"));
    let url = special["url"].as_str().unwrap();
    assert!(!url.contains('#'), "raw # in url: {url}");
    assert!(url.contains("%23"), "stored_as not percent-encoded: {url}");
    assert!(
        url.contains("%2520"),
        "stored_as not percent-encoded: {url}"
    );
    // Every item url fetches the original bytes.
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    for it in &items {
        let url = it["url"].as_str().unwrap();
        let (code, _, body) = http_request(addr, Method::GET, url, vec![], vec![])
            .await
            .unwrap();
        assert_eq!(code, 200, "{url}");
        let name = it["name"].as_str().unwrap();
        let expect = &bytes.iter().find(|(n, _)| n == name).unwrap().1;
        assert_eq!(&body, expect, "{url}");
    }
}

#[tokio::test]
async fn upload_wakes_worker_to_generate() {
    let s = start_server(&[]).await;
    register(s.port, "waker").await;
    upload_four_photos(s.port, "waker").await;
    let mut count = 0u64;
    for _ in 0..100 {
        let (_, v) = req(s.port, Method::GET, "/api/reels?all=1", vec![], vec![]).await;
        count = v["count"].as_u64().unwrap_or(0);
        if count >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(count >= 1, "upload hook should trigger reel generation");
}

#[tokio::test]
async fn no_reels_flag_disables_endpoints() {
    let s = start_server(&["--no-reels"]).await;
    for path in ["/api/reels", "/api/reels/status", "/api/admin/reels/config"] {
        let (code, v) = req(s.port, Method::GET, path, vec![], vec![]).await;
        assert_eq!(code, 503, "{path}: {v}");
        assert_eq!(v["ok"], false, "{path}: {v}");
        assert_eq!(v["error"], "reels disabled", "{path}: {v}");
    }
    let (code, v) = post_json(s.port, "/api/reels/generate", serde_json::json!({})).await;
    assert_eq!(code, 503, "{v}");
}

/// Minimal loopback HTTP stub serving a catalogue and a fake MP3 (for the
/// online-music download path). Returns the base URL; the stub stops when the
/// test process exits.
fn spawn_music_stub() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        // 8000 bytes in 8 chunks (1 KB each, 5 ms apart) so the server relays them
        // incrementally and a mid-stream client abort can be simulated.
        let mp3: std::sync::Arc<Vec<u8>> =
            std::sync::Arc::new((0u32..8000).map(|i| b'a' + (i % 26) as u8).collect());
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mp3 = std::sync::Arc::clone(&mp3);
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut buf = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let req = String::from_utf8_lossy(&head).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                let range = req.lines().find_map(|l| {
                    let l = l.trim();
                    l.to_ascii_lowercase()
                        .strip_prefix("range:")
                        .map(|v| v.trim().to_string())
                });
                let (ctype, mut body): (&str, Vec<u8>) = if path == "/cat.json" {
                    let json = format!(
                        r#"{{"tracks":[{{"id":"stub-bhojpuri","title":"Stub Bhojpuri Song","artist":"Tester","license":"CC0","url":"http://{addr}/stub.mp3","duration":12,"lang":"bhojpuri","tags":["bhojpuri","happy"]}}]}}"#
                    );
                    ("application/json", json.into_bytes())
                } else if path == "/stub.mp3" {
                    ("audio/mpeg", (*mp3).clone())
                } else {
                    ("text/plain", b"not found".to_vec())
                };
                let mut status = "200 OK";
                let mut extra = String::new();
                let ranged = range.is_some();
                if path == "/stub.mp3" {
                    if let Some(r) = range {
                        if let Some(spec) = r.strip_prefix("bytes=") {
                            if let Some((a, b)) = spec.split_once('-') {
                                let start: usize = a.parse().unwrap_or(0);
                                let end: usize =
                                    b.parse().unwrap_or(body.len() - 1).min(body.len() - 1);
                                if start <= end && start < body.len() {
                                    extra = format!(
                                        "content-range: bytes {start}-{end}/{}\r\n",
                                        body.len()
                                    );
                                    status = "206 Partial Content";
                                    body = body[start..=end].to_vec();
                                }
                            }
                        }
                    }
                }
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes());
                if path == "/stub.mp3" && !ranged {
                    // Slow trickle so the server's stream-through relay is observable.
                    for chunk in body.chunks(1000) {
                        if sock.write_all(chunk).is_err() {
                            return;
                        }
                        let _ = sock.flush();
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                } else {
                    let _ = sock.write_all(&body);
                }
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn music_track_streams_with_range_and_downloads_as_attachment() {
    let stub = spawn_music_stub();
    let s = start_server(&[]).await;
    register(s.port, "musu").await;
    // Allow the stub as the owner catalogue (loopback config, partial update).
    let (code, v) = post_json(
        s.port,
        "/api/admin/reels/config",
        serde_json::json!({"allow_online_music": true, "music_sources": [format!("{stub}/cat.json")]}),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(
        v["config"]["music_sources"][0],
        format!("{stub}/cat.json"),
        "{v}"
    );

    // The music list now shows the stub catalogue track with its language.
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/reels/music?lang=bhojpuri",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let sug = v["suggested"].as_array().unwrap();
    assert!(
        sug.iter()
            .any(|t| t["id"] == "stub-bhojpuri" && t["lang"] == "bhojpuri"),
        "{v}"
    );
    assert!(
        sug.iter().all(|t| t["lang"] == "bhojpuri"),
        "lang filter must narrow to bhojpuri: {v}"
    );
    // `all` is a page of the filtered catalogue; `total` counts every match.
    let all = v["all"].as_array().unwrap();
    assert!(
        all.iter()
            .any(|t| t["id"] == "stub-bhojpuri" && t["lang"] == "bhojpuri"),
        "all must include the stub track: {v}"
    );
    assert_eq!(v["total"].as_u64(), Some(all.len() as u64), "{v}");
    assert!(
        all.iter().all(|t| t["lang"] == "bhojpuri"),
        "all honours the lang filter: {v}"
    );
    // Paging: limit/offset slice the same filtered list.
    let (code, p1) = req(
        s.port,
        Method::GET,
        "/api/reels/music?lang=bhojpuri&limit=2&offset=0",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{p1}");
    let (code, p2) = req(
        s.port,
        Method::GET,
        "/api/reels/music?lang=bhojpuri&limit=2&offset=2",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{p2}");
    assert_eq!(p1["all"].as_array().unwrap().len(), 2, "{p1}");
    assert_eq!(p2["all"].as_array().unwrap().len(), 2, "{p2}");
    assert_eq!(p1["total"], v["total"], "{p1}");
    let first_ids: Vec<&str> = p1["all"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    let second_ids: Vec<&str> = p2["all"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_ne!(first_ids, second_ids, "offset must advance the page");
    // Free-text search matches title, artist or album.
    let (code, qv) = req(
        s.port,
        Method::GET,
        "/api/reels/music?q=stub%20bhojpuri",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{qv}");
    let hits = qv["all"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{qv}");
    assert_eq!(hits[0]["id"], "stub-bhojpuri", "{qv}");
    assert_eq!(qv["total"].as_u64(), Some(1), "{qv}");
    let (code, none) = req(
        s.port,
        Method::GET,
        "/api/reels/music?q=zzzz-no-such-song",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{none}");
    assert_eq!(none["all"].as_array().unwrap().len(), 0, "{none}");
    assert_eq!(none["total"].as_u64(), Some(0), "{none}");
    // Suggested stays capped so the reels picker never renders thousands of buttons.
    assert!(
        sug.len() <= 40,
        "suggested should be capped at 40, got {}",
        sug.len()
    );
    // Sort by popularity and title; tracks carry a popularity score.
    let (code, pv) = req(
        s.port,
        Method::GET,
        "/api/reels/music?sort=popular&limit=5",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{pv}");
    let pops: Vec<i64> = pv["all"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["popularity"].as_i64().unwrap_or(-1))
        .collect();
    assert!(pops.iter().all(|p| *p >= 0), "{pv}");
    assert!(
        pops.windows(2).all(|w| w[0] >= w[1]),
        "popular order: {pops:?}"
    );
    let (code, tv) = req(
        s.port,
        Method::GET,
        "/api/reels/music?sort=title&limit=5",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{tv}");
    let titles: Vec<String> = tv["all"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap_or("").to_lowercase())
        .collect();
    assert!(
        titles.windows(2).all(|w| w[0] <= w[1]),
        "title order: {titles:?}"
    );
    // Playing a track bumps its popularity for this account.
    let (code, pv) = req(
        s.port,
        Method::GET,
        "/api/reels/music?q=Stub%20Bhojpuri%20Song",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{pv}");
    assert_eq!(pv["all"].as_array().unwrap().len(), 1, "{pv}");
    let before = pv["all"][0]["popularity"].as_i64().unwrap();
    let (code, played) = post_json(
        s.port,
        "/api/reels/music/play",
        serde_json::json!({"track_id": "stub-bhojpuri"}),
    )
    .await;
    assert_eq!(code, 200, "{played}");
    assert_eq!(played["plays"], 1, "{played}");
    let (_, pv2) = req(
        s.port,
        Method::GET,
        "/api/reels/music?q=Stub%20Bhojpuri%20Song",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(
        pv2["all"][0]["popularity"].as_i64().unwrap(),
        before + 1000,
        "{pv2}"
    );
    // Curated playlists are returned, popularity-sorted.
    let curated = pv["curated"].as_array().unwrap();
    assert!(
        curated
            .iter()
            .any(|c| c["id"] == "top-hits" && c["curated"] == true),
        "{pv}"
    );
    // User playlists: create, list, delete.
    let (code, pl) = post_json(
        s.port,
        "/api/reels/music/playlists",
        serde_json::json!({"name": "My Mix", "track_ids": ["stub-bhojpuri"]}),
    )
    .await;
    assert_eq!(code, 200, "{pl}");
    let pl_id = pl["playlist"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        pl["playlist"]["tracks"].as_array().unwrap().len(),
        1,
        "{pl}"
    );
    let (code, list) = req(
        s.port,
        Method::GET,
        "/api/reels/music/playlists",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{list}");
    assert!(
        list["playlists"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "My Mix" && p["count"] == 1),
        "{list}"
    );
    let (code, del) = req(
        s.port,
        Method::DELETE,
        &format!("/api/reels/music/playlists?id={pl_id}"),
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{del}");
    let (_, list2) = req(
        s.port,
        Method::GET,
        "/api/reels/music/playlists",
        vec![],
        vec![],
    )
    .await;
    assert!(list2["playlists"].as_array().unwrap().is_empty(), "{list2}");
    // Filtering by another language yields nothing from the stub.
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/reels/music?lang=hindi&limit=500",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert!(
        v["suggested"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["id"] != "stub-bhojpuri"),
        "{v}"
    );
    assert!(
        v["all"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["id"] != "stub-bhojpuri"),
        "{v}"
    );

    // Stream with Range: the server downloads the track once, then serves 206.
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    let (code, hdrs, body) = fileserver::transport::http_request(
        addr,
        Method::GET,
        "/api/reels/music/stub-bhojpuri",
        vec![("range", "bytes=4-9".to_string())],
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(code, 206, "{hdrs:?}");
    assert_eq!(body, b"efghij");
    assert_eq!(
        hdrs.get("content-type").unwrap().to_str().unwrap(),
        "audio/mpeg"
    );
    // Download as attachment (the Music player's download button).
    let (code, hdrs, body) = fileserver::transport::http_request(
        addr,
        Method::GET,
        "/api/reels/music/stub-bhojpuri?download=1",
        vec![],
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(code, 200);
    assert_eq!(body.len(), 8000);
    let disp = hdrs
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        disp.starts_with("attachment"),
        "content-disposition: {disp}"
    );
    assert!(
        disp.contains("Stub Bhojpuri Song - Tester.mp3"),
        "download should use a friendly filename: {disp}"
    );
    // Cached under <dest>/reels/audio/ (one download only).
    let audio_dir = s.dest.join("reels").join("audio");
    let cached: Vec<_> = std::fs::read_dir(&audio_dir)
        .unwrap()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .collect();
    assert!(
        cached
            .iter()
            .any(|e| e.file_name().to_string_lossy().ends_with("_stub.mp3")),
        "{cached:?}"
    );
    // Unknown track → 404.
    let (code, _) = req(s.port, Method::GET, "/api/reels/music/nope", vec![], vec![]).await;
    assert_eq!(code, 404);
}

/// Client disconnects mid-download: the server keeps pulling upstream so the cache
/// ends up complete, and until then nothing truncated is recorded in audio.json.
#[tokio::test]
async fn music_track_aborted_client_still_caches_complete_file() {
    let stub = spawn_music_stub();
    let s = start_server(&[]).await;
    register(s.port, "musa").await;
    let (code, v) = post_json(
        s.port,
        "/api/admin/reels/config",
        serde_json::json!({"allow_online_music": true, "music_sources": [format!("{stub}/cat.json")]}),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let addr: SocketAddr = format!("127.0.0.1:{}", s.port).parse().unwrap();
    // Read only the status line and a few bytes, then drop the connection.
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        sock.write_all(
            b"GET /api/reels/music/stub-bhojpuri HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut buf = [0u8; 256];
        let _ = sock.read(&mut buf).await;
        drop(sock);
    }
    // Give the background relay time to finish the ~40 ms upstream trickle.
    let audio_dir = s.dest.join("reels").join("audio");
    let mut cached_file = None;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let files: Vec<_> = std::fs::read_dir(&audio_dir)
            .map(|it| {
                it.flatten()
                    .filter(|e| e.file_name().to_string_lossy().ends_with("_stub.mp3"))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(f) = files.first() {
            cached_file = Some(f.path());
            break;
        }
    }
    let path = cached_file.expect("complete track should be cached despite client abort");
    assert_eq!(
        std::fs::read(&path).unwrap().len(),
        8000,
        "cached file must be the full track, not a truncated fragment"
    );
    let index = std::fs::read_to_string(audio_dir.join("audio.json")).unwrap_or_default();
    assert!(
        index.contains("stub.mp3"),
        "audio.json should record the completed download: {index}"
    );
}

#[tokio::test]
async fn music_track_refused_when_online_music_disabled() {
    let s = start_server(&[]).await;
    register(s.port, "musd").await;
    let (code, v) = post_json(
        s.port,
        "/api/admin/reels/config",
        serde_json::json!({"allow_online_music": false}),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let (code, v) = req(
        s.port,
        Method::GET,
        "/api/reels/music/hi-hare-krishna",
        vec![],
        vec![],
    )
    .await;
    assert_eq!(code, 400, "{v}");
    assert_eq!(v["error"], "online music disabled");
}
