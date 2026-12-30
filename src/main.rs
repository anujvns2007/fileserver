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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let port: u16 = arg_value(&args, "--port")
        .and_then(|v| v.parse().ok())
        .unwrap_or(8765);
    let dest = PathBuf::from(
        arg_value(&args, "--dest").unwrap_or_else(|| "uploads".to_string()),
    );
    let index_path = PathBuf::from(
        arg_value(&args, "--index").unwrap_or_else(|| "assets/index.html".to_string()),
    );
    let dest = std::fs::canonicalize(std::env::current_dir()?)?.join(dest);
    let index_path = std::fs::canonicalize(std::env::current_dir()?)?.join(index_path);

    let store = Arc::new(Store::open(dest.clone())?);
    let ips = quic::lan_addresses();
    let cert = quic::ensure_cert(&dest.join("certs"), &ips)?;

    let tls = RustlsConfig::new(Keycert::new().cert(cert.cert.clone()).key(cert.key.clone()));
    let addr = format!("0.0.0.0:{}", port);

    let state = AppState {
        store: store.clone(),
        index_path: index_path.clone(),
    };
    let app = router(state);

    let tcp = TcpListener::new(addr.clone());
    let quic_listener = QuinnListener::new(tls.clone(), addr.clone());
    let acceptor = tcp.join(quic_listener).bind().await;

    println!("{}", "=".repeat(64));
    println!("File server (Rust/Salvo) is running — no auth, LAN only");
    println!("Dest: {}", dest.display());
    println!("Transports: HTTP/1.1 + h2c + gRPC-Web (TCP {}), HTTP/3/QUIC (UDP {})", port, port);
    println!("Open on your phone (same Wi-Fi):");
    for ip in &ips {
        println!("    http://{}:{}", ip, port);
    }
    println!("    http://localhost:{}   (this computer)", port);
    println!("Press Ctrl+C to stop.");
    println!("{}", "=".repeat(64));

    Server::new(acceptor).serve(app).await;
    Ok(())
}
