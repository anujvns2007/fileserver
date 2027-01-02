use fileserver::http_api::{router, AppState};
use fileserver::{quic, store::Store};
use salvo::conn::rustls::{Keycert, RustlsConfig};
use salvo::conn::{Listener, QuinnListener, TcpListener};
use salvo::prelude::Server;
use std::path::PathBuf;
use std::sync::Arc;

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn print_banner(dest: &std::path::Path, ips: &[String], port: u16, https: bool) {
    println!("{}", "=".repeat(64));
    println!("File server (Rust/Salvo) is running — no auth, LAN only");
    println!("Dest: {}", dest.display());
    println!(
        "Transports: HTTP/1.1 + HTTP/2 + gRPC-Web (TCP {}), HTTP/3/QUIC (UDP {})",
        port, port
    );
    println!("Open on your phone (same Wi-Fi):");
    if https {
        for ip in ips {
            let o: Vec<&str> = ip.split('.').collect();
            if o.len() == 4 {
                let host = format!("{}-{}-{}-{}.my.local-ip.co", o[0], o[1], o[2], o[3]);
                if port == 443 {
                    println!("    https://{}", host);
                } else {
                    println!("    https://{}:{}", host, port);
                }
            }
        }
        if port == 443 {
            println!("    https://localhost   (this computer)");
        } else {
            println!("    https://localhost:{}   (this computer)", port);
        }
    } else {
        for ip in ips {
            println!("    http://{}:{}", ip, port);
        }
        println!("    http://localhost:{}   (this computer)", port);
    }
    println!("Press Ctrl+C to stop.");
    println!("{}", "=".repeat(64));
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("fileserver {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("fileserver {} — LAN photo/file sync server\n\nUsage: fileserver [--port N] [--dest DIR] [--cert-dir DIR] [--tls-cert F --tls-key F [--tls-chain F]] [--http] [--no-quic] [--index FILE] [--local-http PORT] [--models-dir DIR] [--hf-base-url URL] [--no-search] [--reels-dir DIR] [--no-reels] [--version]", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Default to 443 for HTTPS (short URL with no port); 8765 only in --http mode.
    let https = !args.iter().any(|a| a == "--http");
    let port: u16 = arg_value(&args, "--port")
        .and_then(|v| v.parse().ok())
        .unwrap_or(if https { 443 } else { 8765 });
    let dest = PathBuf::from(arg_value(&args, "--dest").unwrap_or_else(|| "uploads".to_string()));
    let index_path = PathBuf::from(
        arg_value(&args, "--index").unwrap_or_else(|| "assets/index.html".to_string()),
    );
    let dest = std::fs::canonicalize(std::env::current_dir()?)?.join(dest);
    let mut index_path = std::fs::canonicalize(std::env::current_dir()?)?.join(index_path.clone());
    if !index_path.exists() {
        // Bundled app: index may sit next to the executable or ../Resources.
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for cand in [
                    dir.join(&index_path),
                    dir.join("..")
                        .join("Resources")
                        .join("assets")
                        .join("index.html"),
                    dir.join("..")
                        .join("share")
                        .join("photosync")
                        .join("assets")
                        .join("index.html"),
                ] {
                    if cand.exists() {
                        index_path = cand;
                        break;
                    }
                }
            }
        }
    }

    let store = Arc::new(Store::open(dest.clone())?);
    // Probe media metadata (EXIF taken_at, video duration) for files uploaded
    // before this existed: background thread so startup is not delayed.
    {
        let bf = store.clone();
        let _ = std::thread::Builder::new()
            .name("media-backfill".into())
            .spawn(move || {
                for (hash, slug, stored_as) in bf.media_meta_missing() {
                    let path = bf.files_dir(&slug).join(&stored_as);
                    let meta = fileserver::media::probe(&path, &stored_as);
                    // Store even an empty result so files without metadata are not
                    // rescanned on every start.
                    let _ = bf.set_media_meta(&hash, meta);
                }
            });
    }
    {
        let (missing, orphans) = store.verify_library();
        if missing > 0 || orphans > 0 {
            tracing::warn!(
                "library check: {} index entr(ies) missing files, {} orphan file(s) on disk",
                missing,
                orphans
            );
            println!(
                "Library check: {} index entr(ies) missing files, {} orphan file(s) on disk",
                missing, orphans
            );
        }
    }
    let search = if args.iter().any(|a| a == "--no-search") {
        None
    } else {
        // --hf-base-url overrides the model download host (same as sources.json).
        if let Some(u) = arg_value(&args, "--hf-base-url") {
            if u.starts_with("http://") || u.starts_with("https://") {
                std::env::set_var("FILESERVER_HF_BASE_URL", u);
            } else {
                eprintln!("--hf-base-url must start with http:// or https://");
                std::process::exit(2);
            }
        }
        let explicit = arg_value(&args, "--models-dir");
        let models_dir = match &explicit {
            Some(d) => PathBuf::from(d),
            None => fileserver::search::models::default_models_dir(),
        };
        let owned = explicit.is_none() || fileserver::search::models::is_owned_default(&models_dir);
        let cfg = fileserver::search::SearchConfig {
            dest: dest.clone(),
            models_dir,
            owned_models_dir: owned,
        };
        Some(fileserver::search::SearchEngine::new(cfg, store.clone()))
    };
    let reels = if args.iter().any(|a| a == "--no-reels") {
        None
    } else {
        let reels_dir = arg_value(&args, "--reels-dir")
            .map(PathBuf::from)
            .unwrap_or_else(|| dest.join("reels"));
        let assets_dir = index_path.parent().map(|p| p.to_path_buf());
        Some(
            fileserver::reels::ReelsEngine::new(
                &reels_dir,
                &dest,
                store.clone(),
                search.clone(),
                assets_dir,
            )
            .map_err(|e| anyhow::anyhow!("reels: {e}"))?,
        )
    };
    let ips = quic::lan_addresses();
    let quic_only = args.iter().any(|a| a == "--no-quic");

    // TLS material: use a trusted wildcard cert (`--tls-cert/--tls-key/--tls-chain`) or
    // the project certs/ directory, else fall back to a generated self-signed cert.
    let mut chain_pem: Option<Vec<u8>> = None;
    let mut reload_dir: Option<PathBuf> = None;
    let (cert_pem, key_pem) = if let Some(c) = arg_value(&args, "--tls-cert") {
        let key = arg_value(&args, "--tls-key")
            .ok_or_else(|| anyhow::anyhow!("--tls-cert requires --tls-key"))?;
        let chain = arg_value(&args, "--tls-chain")
            .map(std::fs::read)
            .transpose()?;
        chain_pem = chain;
        (std::fs::read(c)?, std::fs::read(key)?)
    } else if let Some(c) = arg_value(&args, "--cert-dir") {
        let dir = PathBuf::from(c);
        reload_dir = Some(dir.clone());
        let cert = std::fs::read(dir.join("server.pem"))
            .map_err(|_| anyhow::anyhow!("missing {}/server.pem", dir.display()))?;
        let key = std::fs::read(dir.join("server.key"))
            .map_err(|_| anyhow::anyhow!("missing {}/server.key", dir.display()))?;
        let chain = std::fs::read(dir.join("chain.pem")).ok();
        chain_pem = chain;
        (cert, key)
    } else {
        let cert = quic::ensure_cert(&dest.join("certs"), &ips)?;
        (cert.cert, cert.key)
    };

    let mut bundle = cert_pem.clone();
    if let Some(chain) = &chain_pem {
        bundle.push(b'\n');
        bundle.extend_from_slice(chain);
    }
    let tls = RustlsConfig::new(Keycert::new().cert(bundle).key(key_pem.clone()));
    let tls_https_stream = quic::cert_reload_stream(tls.clone(), reload_dir.clone());
    let tls_quic_stream = quic::cert_reload_stream(tls.clone(), reload_dir.clone());
    let addr = format!("0.0.0.0:{}", port);

    let state = AppState {
        store: store.clone(),
        index_path: index_path.clone(),
        search: search.clone(),
        reels: reels.clone(),
    };
    // Drop thumbnail caches whose file is no longer in the library (deleted while
    // the server was down, or an old hash from a file replaced in place).
    {
        use std::collections::HashSet;
        let live: HashSet<String> = store
            .devices_snapshot()
            .into_iter()
            .flat_map(|rec| store.list(&rec.slug).into_iter().map(|e| e.hash))
            .collect();
        let n = fileserver::thumbs::sweep_orphans(store.dest(), &live);
        if n > 0 {
            tracing::info!("thumbs: swept {n} orphan cache file(s)");
        }
    }
    let app = router(state);

    // Bin retention: purge expired bin items periodically (30-day retention).
    // Purged items are gone for good, so drop their embeddings/faces too.
    {
        let purge_store = store.clone();
        let purge_search = search.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                let hashes = purge_store.purge_expired();
                if !hashes.is_empty() {
                    for h in &hashes {
                        fileserver::thumbs::remove_for_hash(purge_store.dest(), h);
                    }
                    purge_store.remove_media_meta(&hashes);
                    if let Some(e) = &purge_search {
                        e.forget_hashes(&hashes);
                    }
                    tracing::info!("bin: purged {} expired item(s)", hashes.len());
                }
            }
        });
    }

    // Optional plain-HTTP loopback listener for the desktop app (media/img/video
    // tags can't do self-signed certs from a file:// webview).
    if let Some(lp) = arg_value(&args, "--local-http") {
        let lp_addr = format!("127.0.0.1:{}", lp);
        let state2 = AppState {
            store: store.clone(),
            index_path: index_path.clone(),
            search: search.clone(),
            reels: reels.clone(),
        };
        let app2 = router(state2);
        let l = TcpListener::new(lp_addr.clone()).bind().await;
        tokio::spawn(async move {
            Server::new(l).serve(app2).await;
        });
        println!("Local HTTP (desktop): http://{}", lp_addr);
    }

    // Spawn the listener(s), then wait for SIGINT/SIGTERM and stop gracefully so
    // in-flight uploads finish and metadata is synced. The acceptor types differ
    // per listener mode, so each branch spawns its own serve task.
    let (handle, serve): (salvo::server::ServerHandle, tokio::task::JoinHandle<()>) = if https {
        let tcp = TcpListener::new(addr.clone()).rustls(tls_https_stream);
        let quic_listener = QuinnListener::new(tls_quic_stream, addr.clone());
        if quic_only {
            let acceptor = quic_listener.bind().await;
            print_banner(&dest, &ips, port, true);
            let server = Server::new(acceptor);
            let handle = server.handle();
            (handle, tokio::spawn(async move { server.serve(app).await }))
        } else {
            let acceptor = tcp.join(quic_listener).bind().await;
            print_banner(&dest, &ips, port, true);
            let server = Server::new(acceptor);
            let handle = server.handle();
            (handle, tokio::spawn(async move { server.serve(app).await }))
        }
    } else {
        let tcp = TcpListener::new(addr.clone());
        let quic_listener = QuinnListener::new(tls.clone(), addr.clone());
        if quic_only {
            let acceptor = quic_listener.bind().await;
            print_banner(&dest, &ips, port, false);
            let server = Server::new(acceptor);
            let handle = server.handle();
            (handle, tokio::spawn(async move { server.serve(app).await }))
        } else {
            let acceptor = tcp.join(quic_listener).bind().await;
            print_banner(&dest, &ips, port, false);
            let server = Server::new(acceptor);
            let handle = server.handle();
            (handle, tokio::spawn(async move { server.serve(app).await }))
        }
    };
    wait_for_shutdown().await;
    tracing::info!("shutdown signal received; stopping gracefully");
    let store_for_wait = store.clone();
    handle.stop_graceful(Some(std::time::Duration::from_secs(15)));
    let _ = tokio::time::timeout(std::time::Duration::from_secs(20), serve).await;
    // Best-effort: drop in-memory upload sessions and sweep temp files only after
    // the server stopped accepting; a short wait lets finalizers finish.
    for _ in 0..20 {
        if store_for_wait.active_uploads() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    store_for_wait.sweep_tmp();
    Ok(())
}

/// Resolve on the first SIGINT/SIGTERM (Unix) or Ctrl+C elsewhere.
async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
