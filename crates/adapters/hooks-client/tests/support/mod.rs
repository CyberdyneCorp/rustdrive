//! An in-process hooks role that follows a script, until the real one
//! (`rustdrive-hooks-wasmtime`) runs in these tests.

#![allow(dead_code, reason = "each test binary uses part of the support module")]
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use rustdrive_application::AppError;
use rustdrive_application::fakes::FakeEgress;
use rustdrive_application::ports::{ComponentSource, FileInfo, HookHost, HookLimits, HookRun};
use rustdrive_domain::{
    EgressAllowlist, HookComponentId, HookName, HookTrigger, NodeId, TenantId, VersionId,
};
use rustdrive_hooks_client::{ClientSettings, HooksClient};
use rustdrive_hooks_protocol::{CallerMessage, WorkerFramed, WorkerMessage, worker};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

pub const TOKEN: &str = "0123456789abcdef0123456789abcdef";

pub type Conn = WorkerFramed<TcpStream>;

/// A listener serving each connection with `script`, until the handle is aborted.
pub async fn scripted<F, Fut>(script: F) -> (SocketAddr, JoinHandle<()>)
where
    F: Fn(Conn) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let script = Arc::new(script);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let script = script.clone();
            tokio::spawn(async move { script(worker(stream)).await });
        }
    });
    (addr, handle)
}

/// The next caller message.
pub async fn recv(conn: &mut Conn) -> CallerMessage {
    conn.next()
        .await
        .expect("a message")
        .expect("a valid frame")
}

pub async fn send(conn: &mut Conn, message: WorkerMessage) {
    conn.send(message).await.unwrap();
}

/// Reads the hello, checks it, and returns the next message (the operation).
pub async fn hello(conn: &mut Conn) -> CallerMessage {
    match recv(conn).await {
        CallerMessage::Hello { version, token } => {
            assert_eq!(version, rustdrive_hooks_protocol::PROTOCOL_VERSION);
            assert_eq!(token, TOKEN);
        }
        other => panic!("expected a hello, got {other:?}"),
    }
    recv(conn).await
}

pub fn client(addr: SocketAddr, egress: Arc<FakeEgress>) -> HooksClient {
    let mut settings = ClientSettings::new(addr.to_string(), TOKEN);
    settings.grace = Duration::from_millis(200);
    settings.connect_timeout = Duration::from_millis(500);
    HooksClient::new(settings, egress)
}

/// Component bytes, counted when loaded.
#[derive(Debug, Default)]
pub struct Wasm {
    pub bytes: Bytes,
    pub loads: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl ComponentSource for Wasm {
    async fn wasm(&self) -> Result<Bytes, AppError> {
        self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self.bytes.clone())
    }
}

/// A host over fixed bytes and one metadata document.
pub struct Host {
    pub data: Bytes,
    pub doc: Option<String>,
}

#[async_trait]
impl HookHost for Host {
    async fn read_chunk(&self, offset: u64, len: u32) -> Result<Bytes, String> {
        let start = usize::try_from(offset).unwrap().min(self.data.len());
        let end = (start + len as usize).min(self.data.len());
        Ok(self.data.slice(start..end))
    }

    async fn get_metadata(&self, namespace: &str) -> Result<Option<String>, String> {
        match namespace {
            "hook.reader" => Ok(self.doc.clone()),
            _ => Err("not readable".into()),
        }
    }
}

pub fn run(trigger: HookTrigger, source: Arc<Wasm>, budget: Duration) -> HookRun {
    HookRun {
        tenant: TenantId::from_uuid(uuid::Uuid::from_u128(1)),
        component: HookComponentId::from_uuid(uuid::Uuid::from_u128(2)),
        hook: HookName::parse("reader").unwrap(),
        sha256: "ab".repeat(32),
        source,
        trigger,
        file: FileInfo {
            node_id: NodeId::from_uuid(uuid::Uuid::from_u128(3)),
            version_id: VersionId::from_uuid(uuid::Uuid::from_u128(4)),
            name: "a.txt".into(),
            mime: "text/plain".into(),
            size: 5,
            path: "/a.txt".into(),
        },
        limits: HookLimits {
            fuel: 1000,
            memory_bytes: 1 << 20,
            budget,
            max_read_bytes: 1 << 20,
        },
        allowlist: EgressAllowlist::any(),
    }
}
