//! A local TLS server signed by the test CA in `testdata/`, and a plain TCP listener, both
//! counting the connections they accept, so a test can prove that nothing connected.

use std::fmt::Write as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::ServerConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

pub const CA: &[u8] = include_bytes!("../../testdata/ca.pem");

/// What the server answers.
#[derive(Debug, Clone)]
pub enum Reply {
    /// `status` with an empty body and `extra` headers.
    Status(u16, Vec<(&'static str, String)>),
    /// `200` with `len` bytes, with or without a `content-length`.
    Body { len: usize, declared: bool },
    /// Accepts the request and never answers.
    Stall,
}

/// A running server and what it saw.
#[derive(Debug, Clone)]
pub struct Seen {
    pub addr: SocketAddr,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
    sni: Arc<Mutex<Vec<Option<String>>>>,
}

impl Seen {
    fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            connections: Arc::default(),
            requests: Arc::default(),
            sni: Arc::default(),
        }
    }

    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Each request's head and body as text.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    pub fn sni(&self) -> Vec<Option<String>> {
        self.sni.lock().unwrap().clone()
    }
}

fn tls_config(name: &str) -> Arc<ServerConfig> {
    let pem = |ext: &str| {
        std::fs::read(format!(
            "{}/testdata/{name}.{ext}",
            env!("CARGO_MANIFEST_DIR")
        ))
    };
    let certs = CertificateDer::pem_slice_iter(&pem("pem").unwrap())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_slice(&pem("key").unwrap()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    Arc::new(config)
}

/// A TLS server on 127.0.0.1 presenting the certificate for `name` (`egress.test` or
/// `other.test`) and answering every request with `reply`.
pub async fn tls(name: &str, reply: Reply) -> Seen {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let seen = Seen::new(listener.local_addr().unwrap());
    let acceptor = TlsAcceptor::from(tls_config(name));
    let state = seen.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            state.connections.fetch_add(1, Ordering::SeqCst);
            let (acceptor, state, reply) = (acceptor.clone(), state.clone(), reply.clone());
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(tcp).await else {
                    return;
                };
                let sni = stream.get_ref().1.server_name().map(str::to_owned);
                state.sni.lock().unwrap().push(sni);
                let request = read_request(&mut stream).await;
                state.requests.lock().unwrap().push(request);
                answer(&mut stream, &reply).await;
            });
        }
    });
    seen
}

/// A plain TCP listener on 127.0.0.1 that accepts and counts connections, answering nothing.
pub async fn listener() -> Seen {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let seen = Seen::new(listener.local_addr().unwrap());
    let state = seen.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            state.connections.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                drop(tcp);
            });
        }
    });
    seen
}

/// The request head and a body of `content-length` bytes.
async fn read_request<S: AsyncRead + Unpin>(stream: &mut S) -> String {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(end) = find(&data, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if data.len() >= end + 4 + len {
                break;
            }
        }
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn answer<S: AsyncWrite + Unpin>(stream: &mut S, reply: &Reply) {
    match reply {
        Reply::Status(status, extra) => {
            let mut head = format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\n");
            for (name, value) in extra {
                let _ = write!(head, "{name}: {value}\r\n");
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes()).await;
        }
        Reply::Body { len, declared } => {
            let head = if *declared {
                format!("HTTP/1.1 200 OK\r\ncontent-length: {len}\r\n\r\n")
            } else {
                "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n".to_owned()
            };
            let _ = stream.write_all(head.as_bytes()).await;
            let chunk = vec![b'x'; 16 * 1024];
            let mut left = *len;
            while left > 0 {
                let n = left.min(chunk.len());
                if stream.write_all(&chunk[..n]).await.is_err() {
                    return;
                }
                left -= n;
            }
        }
        Reply::Stall => tokio::time::sleep(Duration::from_secs(3600)).await,
    }
    let _ = stream.shutdown().await;
}
