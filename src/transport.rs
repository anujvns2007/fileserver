//! Client-side transport ladder used by `fsclient` and integration tests.
//!
//! Order: QUIC (HTTP/3 via quinn + h3) → gRPC over h2c → HTTP multipart.
//! LAN-only: the QUIC client accepts the server's self-signed certificate.

use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Uri};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Quic,
    Grpc,
    Http,
}

impl std::fmt::Display for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Transport::Quic => "quic",
            Transport::Grpc => "grpc",
            Transport::Http => "http",
        })
    }
}

#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Build a QUIC endpoint + connection to `host:port` (self-signed cert accepted).
pub async fn quic_connect(addr: SocketAddr, server_name: &str) -> Result<quinn::Connection> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h3".to_vec()];

    let client_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(cfg)?;
    let mut client_cfg = quinn::ClientConfig::new(Arc::new(client_crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(Duration::from_secs(30).try_into()?));
    transport.keep_alive_interval(Some(Duration::from_secs(5)));
    transport.datagram_receive_buffer_size(None);
    client_cfg.transport_config(Arc::new(transport));

    let bind: SocketAddr = if addr.is_ipv6() {
        "[::]:0".parse()?
    } else {
        "0.0.0.0:0".parse()?
    };
    let mut endpoint = quinn::Endpoint::client(bind)?;
    endpoint.set_default_client_config(client_cfg);
    let conn = endpoint
        .connect(addr, server_name)
        .context("quic connect init")?
        .await
        .context("quic handshake")?;
    Ok(conn)
}

/// A tiny HTTP/3 client wrapper (one connection, sequential requests).
pub struct H3Client {
    _conn: h3::client::Connection<h3_quinn::Connection, Bytes>,
    _send: h3::client::SendRequest<h3_quinn::Connection, Bytes>,
    _driver: tokio::task::JoinHandle<()>,
}

impl H3Client {
    pub async fn connect(addr: SocketAddr, server_name: &str) -> Result<Self> {
        let conn = quic_connect(addr, server_name).await?;
        let h3conn = h3_quinn::Connection::new(conn);
        let (mut driver, send) = h3::client::new(h3conn).await.context("h3 client new")?;
        let driver_task = tokio::spawn(async move {
            let _ = futures_util::future::poll_fn(|cx| driver.poll_close(cx)).await;
        });
        // The driver must be driven for requests to make progress; h3::client::new
        // returns a Connection whose driver is the same object. To keep it simple we
        // need to drive it concurrently, so spawn a task that owns it.
        // Re-create: since h3 0.0.x needs the Connection driven, we cannot return
        // both here without the driver. Use a channel-based approach instead: spawn
        // the whole request in a helper. For simplicity, the caller uses `h3_request`.
        drop(send);
        drop(driver_task);
        Err(anyhow!(
            "H3Client::connect unused: use h3_exchange helper instead"
        ))
    }
}

/// Perform one HTTP/3 request/response over a new QUIC connection.
/// Returns (status, headers, body bytes).
pub async fn h3_exchange(
    addr: SocketAddr,
    server_name: &str,
    method: Method,
    path: &str,
    headers: Vec<(&str, String)>,
    body: Vec<u8>,
) -> Result<(u16, HeaderMap, Vec<u8>)> {
    let conn = quic_connect(addr, server_name).await?;
    let h3conn = h3_quinn::Connection::new(conn);
    let (mut driver, mut send_request) = h3::client::new(h3conn).await.context("h3 client new")?;

    // Drive the connection in the background while we do the exchange.
    let driver_task = tokio::spawn(async move {
        let _ = futures_util::future::poll_fn(|cx| driver.poll_close(cx)).await;
    });

    let uri: Uri = format!("https://{}{}", server_name, path).parse()?;
    let mut req = Request::builder().method(method.clone()).uri(uri);
    for (k, v) in &headers {
        let name = http::header::HeaderName::from_bytes(k.as_bytes())?;
        req = req.header(name, HeaderValue::from_str(v)?);
    }
    let req = req.body(())?;

    let res = async {
        let mut stream = send_request
            .send_request(req)
            .await
            .context("h3 send_request")?;
        if !body.is_empty() {
            stream
                .send_data(Bytes::from(body))
                .await
                .context("h3 send_data")?;
        }
        stream.finish().await.context("h3 finish")?;
        let resp = stream.recv_response().await.context("h3 recv_response")?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let mut out = Vec::new();
        while let Some(mut chunk) = stream.recv_data().await.context("h3 recv_data")? {
            use bytes::Buf;
            while chunk.has_remaining() {
                let n = chunk.chunk().len();
                out.extend_from_slice(&chunk.copy_to_bytes(n));
            }
        }
        Ok::<_, anyhow::Error>((status, headers, out))
    }
    .await;

    driver_task.abort();
    res
}

/// gRPC request over cleartext HTTP/2 (h2c) using hyper.
pub async fn h2c_request(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: Vec<(&str, String)>,
    body: Vec<u8>,
) -> Result<(u16, HeaderMap, Vec<u8>)> {
    let stream = tokio::net::TcpStream::connect(addr).await?;
    let (mut sender, conn) = hyper::client::conn::http2::handshake(
        hyper_util::rt::TokioExecutor::new(),
        hyper_util::rt::TokioIo::new(stream),
    )
    .await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let uri: Uri = format!("http://{}{}", addr, path).parse()?;
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in &headers {
        let name = http::header::HeaderName::from_bytes(k.as_bytes())?;
        req = req.header(name, HeaderValue::from_str(v)?);
    }
    let req = req.body(http_body_util::Full::new(Bytes::from(body)))?;
    let resp = sender.send_request(req).await?;
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let body = http_body_util::BodyExt::collect(resp.into_body())
        .await?
        .to_bytes()
        .to_vec();
    Ok((status, headers, body))
}

/// Plain HTTP/1.1 request via hyper.
pub async fn http_request(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: Vec<(&str, String)>,
    body: Vec<u8>,
) -> Result<(u16, HeaderMap, Vec<u8>)> {
    let stream = tokio::net::TcpStream::connect(addr).await?;
    let (mut sender, conn) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let uri: Uri = format!("http://{}{}", addr, path).parse()?;
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in &headers {
        let name = http::header::HeaderName::from_bytes(k.as_bytes())?;
        req = req.header(name, HeaderValue::from_str(v)?);
    }
    let req = req.body(http_body_util::Full::new(Bytes::from(body)))?;
    let resp = sender.send_request(req).await?;
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let body = http_body_util::BodyExt::collect(resp.into_body())
        .await?
        .to_bytes()
        .to_vec();
    Ok((status, headers, body))
}

/// Probe which transports the server answers on, in QUIC → gRPC → HTTP order.
pub async fn negotiate(addr: SocketAddr) -> Transport {
    if h3_exchange(
        addr,
        "localhost",
        Method::GET,
        "/api/health",
        vec![],
        vec![],
    )
    .await
    .is_ok()
    {
        return Transport::Quic;
    }
    if h2c_request(
        addr,
        Method::POST,
        "/fs.Files/ListFiles",
        vec![("content-type", "application/grpc".to_string())],
        vec![0, 0, 0, 0, 0],
    )
    .await
    .is_ok()
    {
        return Transport::Grpc;
    }
    Transport::Http
}

/// gRPC frame for a prost message.
pub fn grpc_frame(msg: &impl prost::Message) -> Vec<u8> {
    let payload = msg.encode_to_vec();
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    out
}

/// Decode one gRPC response message from a body (handles gRPC-Web trailer frame by stopping at MSB frame).
pub fn decode_grpc_body(body: &[u8]) -> Result<(Vec<u8>, Option<String>)> {
    if body.len() < 5 {
        return Err(anyhow!("response too short"));
    }
    let len = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
    if body.len() < 5 + len {
        return Err(anyhow!("truncated grpc response"));
    }
    let msg = body[5..5 + len].to_vec();
    let mut status = None;
    let rest = &body[5 + len..];
    if rest.len() >= 5 && rest[0] & 0x80 != 0 {
        let tlen = u32::from_be_bytes([rest[1], rest[2], rest[3], rest[4]]) as usize;
        if rest.len() >= 5 + tlen {
            let text = String::from_utf8_lossy(&rest[5..5 + tlen]).to_string();
            for line in text.split("\r\n") {
                if let Some(v) = line.strip_prefix("grpc-status:") {
                    status = Some(v.trim().to_string());
                }
            }
        }
    }
    Ok((msg, status))
}
