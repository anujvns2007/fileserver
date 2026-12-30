//! Self-signed cert generation for QUIC/HTTP3 (LAN-only, no trust chain needed).

use rcgen::{generate_simple_self_signed, CertifiedKey};
use std::io;
use std::path::Path;

pub struct CertPem {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

/// Load cert+key from `cert_dir`, generating a self-signed pair on first run.
pub fn ensure_cert(cert_dir: &Path, lan_ips: &[String]) -> io::Result<CertPem> {
    std::fs::create_dir_all(cert_dir)?;
    let cert_path = cert_dir.join("cert.pem");
    let key_path = cert_dir.join("key.pem");
    if cert_path.exists() && key_path.exists() {
        let cert = std::fs::read(&cert_path)?;
        let key = std::fs::read(&key_path)?;
        return Ok(CertPem { cert, key });
    }
    let mut names = vec![
        "localhost".to_string(),
        "fileserver.local".to_string(),
        "127.0.0.1".to_string(),
    ];
    for ip in lan_ips {
        if !names.contains(ip) {
            names.push(ip.clone());
        }
    }
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed(names)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
    let cert_pem = cert.pem();
    let key_pem = signing_key.serialize_pem();
    std::fs::write(&cert_path, cert_pem.as_bytes())?;
    std::fs::write(&key_path, key_pem.as_bytes())?;
    Ok(CertPem {
        cert: cert_pem.into_bytes(),
        key: key_pem.into_bytes(),
    })
}

/// Best-effort LAN IPv4 addresses (same probing as the original server).
pub fn lan_addresses() -> Vec<String> {
    let mut out = Vec::new();
    for iface in ["en0", "en1"] {
        if let Ok(res) = std::process::Command::new("ipconfig")
            .args(["getifaddr", iface])
            .output()
        {
            let s = String::from_utf8_lossy(&res.stdout).trim().to_string();
            if !s.is_empty() && !out.contains(&s) {
                out.push(s);
            }
        }
    }
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip().to_string();
                if !ip.starts_with("127.") && !out.contains(&ip) {
                    out.push(ip);
                }
            }
        }
    }
    out
}
