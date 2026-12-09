//! The real IPFS and Arweave nodes the gate runs against, and the fake world's job loop.
//!
//! `RUSTDRIVE_KUBO_URL` (the Kubo RPC), `RUSTDRIVE_CLUSTER_URL` (IPFS Cluster in front of it),
//! `RUSTDRIVE_KUBO_CLI` (the pinned Kubo CLI) and `RUSTDRIVE_ARLOCAL_URL` name them, as in
//! `decentral.yml`. A test whose variable is unset is skipped; one whose variable is set fails
//! when the service does not answer (decision C21).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::TryStreamExt as _;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::jobs::{
    Backoff, Finished, JobHandler, JobRegistry, JobRunner, WorkerSettings,
};
use rustdrive_application::ports::blob_store::ByteRange;
use rustdrive_application::ports::{
    EgressClient, EgressMethod, EgressRequest, IdGen as _, IpfsPort,
};
use rustdrive_arweave::wallet::Wallet;
use rustdrive_arweave::{ArweaveAdapter, Transport};
use rustdrive_domain::{Cid, EgressAllowlist};
use rustdrive_egress::{EgressGuard, EgressSettings};
use rustdrive_ipfs_kubo::{ClusterIpfs, ClusterSettings, KuboIpfs, KuboSettings};
use sha2::{Digest as _, Sha256};

/// The Arweave test wallet of the adapter's own tests (a throwaway key arlocal mints to).
pub const TEST_WALLET: &[u8] =
    include_bytes!("../../../../adapters/arweave/testdata/test-wallet.json");

fn var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim_end_matches('/').to_owned())
}

pub fn kubo_url() -> Option<String> {
    var("RUSTDRIVE_KUBO_URL")
}

pub fn cluster_url() -> Option<String> {
    var("RUSTDRIVE_CLUSTER_URL")
}

pub fn arlocal_url() -> Option<String> {
    var("RUSTDRIVE_ARLOCAL_URL")
}

/// The pinned Kubo CLI; required whenever `RUSTDRIVE_KUBO_URL` is set.
pub fn kubo_cli() -> Option<PathBuf> {
    let cli = std::env::var_os("RUSTDRIVE_KUBO_CLI").map(PathBuf::from);
    assert!(
        cli.is_some() || kubo_url().is_none(),
        "RUSTDRIVE_KUBO_URL is set but RUSTDRIVE_KUBO_CLI is not"
    );
    cli
}

fn kubo_settings(url: &str) -> KuboSettings {
    KuboSettings {
        rpc_url: url.to_owned(),
        timeout: Duration::from_secs(300),
    }
}

/// The `sidecar` adapter (`ipfs.mode = "sidecar"`).
pub fn kubo(url: &str) -> Arc<dyn IpfsPort> {
    Arc::new(KuboIpfs::new(&kubo_settings(url)).unwrap())
}

/// The `cluster` adapter (`ipfs.mode = "cluster"`), IPNS through the Kubo peer.
pub fn cluster(cluster_url: &str, kubo_url: &str) -> Arc<dyn IpfsPort> {
    let settings = ClusterSettings {
        cluster_url: cluster_url.to_owned(),
        token: None,
        kubo: kubo_settings(kubo_url),
    };
    Arc::new(ClusterIpfs::new(&settings).unwrap())
}

/// The guard with the development overrides on: arlocal listens on loopback over plain HTTP
/// (decision C9).
pub fn relaxed_egress() -> Arc<dyn EgressClient> {
    let settings = EgressSettings {
        allow_private_targets: true,
        allow_http: true,
        ..EgressSettings::default()
    };
    Arc::new(EgressGuard::new(settings).unwrap())
}

pub fn wallet() -> Wallet {
    Wallet::from_jwk(TEST_WALLET).unwrap()
}

/// A GET through the guard: arlocal's `/mint`, `/mine` and gateway reads.
pub async fn get(url: &str) -> (u16, Vec<u8>) {
    let response = relaxed_egress()
        .send(EgressRequest {
            allowlist: EgressAllowlist::any(),
            method: EgressMethod::Get,
            url: url.to_owned(),
            headers: Vec::new(),
            body: axum::body::Bytes::new(),
        })
        .await
        .unwrap();
    (response.status, response.body.to_vec())
}

/// The worker's `direct` adapter on arlocal with the funded test wallet.
pub async fn arweave(url: &str) -> Arc<ArweaveAdapter> {
    let wallet = wallet();
    let mint = format!("{url}/mint/{}/1000000000000000", wallet.address());
    assert_eq!(get(&mint).await.0, 200, "arlocal is not reachable at {url}");
    arweave_with(url, Some(wallet))
}

/// An adapter on `url` with `wallet` (none: an API node's).
pub fn arweave_with(url: &str, wallet: Option<Wallet>) -> Arc<ArweaveAdapter> {
    let wallet_address = wallet.as_ref().map(|w| w.address().to_owned());
    let settings = rustdrive_arweave::ArweaveSettings {
        gateway_url: url.to_owned(),
        transport: Transport::Direct,
        wallet,
        wallet_address,
    };
    Arc::new(ArweaveAdapter::new(settings, relaxed_egress()).unwrap())
}

/// Mines one arlocal block. arlocal answers 404 now and then while it unbundles a posted
/// bundle, so mining is retried, one test at a time.
pub async fn mine(url: &str) {
    static MINING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = MINING.lock().await;
    for _ in 0..20 {
        if get(&format!("{url}/mine")).await.0 == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("arlocal /mine keeps failing");
}

/// A world whose IDs no earlier run used: the IPFS keys, Arweave tags and arlocal items of
/// a run never meet another run's on a long-lived node.
pub fn world() -> FakeWorld {
    let world = FakeWorld::new();
    world.ids.continue_after(run_nonce());
    world
}

/// A number no other run of this binary picks.
pub fn run_nonce() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seed = format!(
        "{nanos}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let digest = Sha256::digest(seed.as_bytes());
    // Half the range: the fake IDs count up from it.
    u64::from_be_bytes(digest[..8].try_into().unwrap()) >> 1
}

/// `len` bytes no other run produced.
pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 32);
    let mut block = Sha256::digest(run_nonce().to_be_bytes()).to_vec();
    while out.len() < len {
        block = Sha256::digest(&block).to_vec();
        out.extend_from_slice(&block);
    }
    out.truncate(len);
    out
}

/// Whether `haystack` contains `needle` anywhere.
pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Whether any of three 64-byte windows of `plaintext` (start, middle, end) is in `bytes`.
pub fn leaks(bytes: &[u8], plaintext: &[u8]) -> bool {
    let n = plaintext.len().min(64);
    let at = [0, plaintext.len() / 2, plaintext.len() - n];
    at.iter()
        .any(|&start| contains(bytes, &plaintext[start.min(plaintext.len() - n)..][..n]))
}

/// Every byte the node serves for `cid`.
pub async fn cat(ipfs: &dyn IpfsPort, cid: &Cid, len: u64) -> Vec<u8> {
    let range = ByteRange::new(0, len - 1).unwrap();
    let body = ipfs.cat_range(cid, range).await.unwrap();
    body.try_fold(Vec::new(), |mut all, chunk| async move {
        all.extend_from_slice(&chunk);
        Ok(all)
    })
    .await
    .unwrap()
}

/// `ipfs add --only-hash --cid-version=1 --raw-leaves` of `bytes` by the pinned CLI.
pub fn cli_cid(cli: &std::path::Path, bytes: &[u8]) -> String {
    // The CLI locks its repository: one call at a time.
    static CLI: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = CLI
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.compat/publishing-gate");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("ciphertext-{}.bin", run_nonce()));
    std::fs::write(&path, bytes).unwrap();
    let out = std::process::Command::new(cli)
        .args([
            "add",
            "--only-hash",
            "--cid-version=1",
            "--raw-leaves",
            "-Q",
        ])
        .arg(&path)
        .output()
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A raw Kubo RPC call the adapter does not make (`name/resolve`), as JSON.
pub async fn kubo_rpc(url: &str, command: &str, arg: &str) -> serde_json::Value {
    let response = reqwest::Client::new()
        .post(format!("{url}/api/v0/{command}"))
        .query(&[("arg", arg)])
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert!(status.is_success(), "{command} {arg}: {status} {body}");
    serde_json::from_str(&body).unwrap()
}

/// The raw body of a Kubo RPC call (`cat` of a path).
pub async fn kubo_rpc_raw(url: &str, command: &str, arg: &str) -> Vec<u8> {
    let response = reqwest::Client::new()
        .post(format!("{url}/api/v0/{command}"))
        .query(&[("arg", arg)])
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{command} {arg}");
    response.bytes().await.unwrap().to_vec()
}

/// A job loop over the fake world: the given handlers, retries after a second.
pub fn runner(world: &FakeWorld, handlers: Vec<Arc<dyn JobHandler>>) -> JobRunner {
    let mut registry = JobRegistry::new();
    for handler in handlers {
        registry.register(handler, 4).unwrap();
    }
    JobRunner::new(
        world.uow.clone(),
        world.clock.clone(),
        Arc::new(registry),
        WorkerSettings {
            worker_id: format!("gate-{}", world.ids.next()),
            lease: Duration::from_secs(600),
            backoff: Backoff::default(),
        },
    )
}

/// Runs every due job until none is left; each must succeed.
pub async fn run_due(runner: &JobRunner) -> usize {
    let mut ran = 0;
    while let Some(job) = runner.claim().await.unwrap() {
        let finished = runner.run_claimed(&job).await.unwrap();
        assert_eq!(
            finished,
            Finished::Succeeded,
            "{} {}",
            job.kind,
            job.payload
        );
        ran += 1;
    }
    ran
}

/// Mines a block, moves the fake clock past the poll interval and runs the due jobs, until
/// `done` holds (at most 30 rounds).
pub async fn mine_until<F, Fut>(world: &FakeWorld, runner: &JobRunner, url: &str, mut done: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..30 {
        run_due(runner).await;
        if done().await {
            return;
        }
        mine(url).await;
        world.clock.advance(Duration::from_secs(61));
        // arlocal unbundles a posted bundle in the background.
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("not done after 30 blocks");
}
