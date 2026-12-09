//! The shipped job queue across `rustdrive serve` processes (phase 7, tasks 1.3 and 1.4;
//! decision S5).
//!
//! The job is a real one: the `virus_scan` of a file-request upload, whose effect is the
//! release of the quarantined file (`file.created` and `file_request.upload_received`, once).
//! clamd is a stub in this test, so a scan can be held open, answered clean or cut off.
//!
//! - A worker killed with `SIGKILL` while it scans: another worker runs the job again once the
//!   lease has expired (not before), and the file is released exactly once.
//! - Every attempt failing: the job is dead-lettered after `jobs.max_attempts`. The dead letter
//!   is listed on any API node, only to an admin (a member gets 403 on every node, for the list
//!   and the requeue); an admin requeues it on another node, and the next run releases the file.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (Postgres whose role may create databases, and `psql`)
//! and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev credentials); skipped when
//! either is unset. Each test drops its database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::admin::{JobState, ListJobsQuery};
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::file_requests::{CreateFileRequestRequest, RequestUploadQuery};
use rustdrive_client::types::files::{CreateFileRequest, CreateKind};

use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase};

const ORG: &str = "org-jobs";
/// `jobs.lease_seconds` of every node: short, so a reclaim fits in a test.
const LEASE: Duration = Duration::from_secs(6);

/// What the stub answers a scan whose content it has read in full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Keep the connection open without an answer until the verdict changes.
    Hold,
    /// `stream: OK`.
    Clean,
    /// Close the connection without an answer: the scanner is unavailable.
    Drop,
}

/// A clamd that speaks `INSTREAM` and answers as told.
#[derive(Debug)]
struct Clamd {
    addr: String,
    verdict: Mutex<Verdict>,
    /// Scans whose content arrived in full, and when each did.
    scans: Mutex<Vec<Instant>>,
}

impl Clamd {
    fn start(verdict: Verdict) -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let clamd = Arc::new(Self {
            addr: listener.local_addr().unwrap().to_string(),
            verdict: Mutex::new(verdict),
            scans: Mutex::default(),
        });
        let server = clamd.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = server.clone();
                std::thread::spawn(move || server.serve(stream));
            }
        });
        clamd
    }

    fn set(&self, verdict: Verdict) {
        *self.verdict.lock().unwrap_or_else(PoisonError::into_inner) = verdict;
    }

    fn verdict(&self) -> Verdict {
        *self.verdict.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn scans(&self) -> Vec<Instant> {
        self.scans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn serve(&self, mut conn: TcpStream) {
        if read_instream(&mut conn).is_err() {
            return;
        }
        self.scans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Instant::now());
        loop {
            match self.verdict() {
                Verdict::Hold => std::thread::sleep(Duration::from_millis(50)),
                Verdict::Clean => {
                    let _ = conn.write_all(b"stream: OK\0");
                    return;
                }
                Verdict::Drop => return,
            }
        }
    }
}

/// Reads the command and every frame up to the zero-length end mark.
fn read_instream(conn: &mut TcpStream) -> std::io::Result<()> {
    let mut command = [0u8; 10];
    conn.read_exact(&mut command)?;
    assert_eq!(&command, b"zINSTREAM\0");
    loop {
        let mut len = [0u8; 4];
        conn.read_exact(&mut len)?;
        let len = u32::from_be_bytes(len) as usize;
        if len == 0 {
            return Ok(());
        }
        std::io::copy(&mut conn.take(len as u64), &mut std::io::sink())?;
    }
}

/// A cluster whose nodes scan with `clamd` and lease jobs for [`LEASE`].
struct Env {
    cluster: Cluster,
    issuer: Arc<TestIssuer>,
    clamd: Arc<Clamd>,
    _dir: tempfile::TempDir,
}

impl Env {
    async fn new(verdict: Verdict, max_attempts: u32) -> Option<Self> {
        let (Ok(db), Ok(s3)) = (
            std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
            std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
        ) else {
            eprintln!("skipped: RUSTDRIVE_TEST_DATABASE_URL and RUSTDRIVE_CONFORMANCE_ENDPOINT");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
        let mut cluster = Cluster::new(TestDatabase::new(&db), &s3, &issuer.url, dir.path()).await;
        let clamd = Clamd::start(verdict);
        cluster.set("RUSTDRIVE_VIRUS_SCAN__CLAMD_ADDR", &clamd.addr);
        cluster.set("RUSTDRIVE_VIRUS_SCAN__TIMEOUT_SECONDS", "120");
        cluster.set(
            "RUSTDRIVE_JOBS__LEASE_SECONDS",
            &LEASE.as_secs().to_string(),
        );
        cluster.set("RUSTDRIVE_JOBS__POLL_INTERVAL_MS", "200");
        cluster.set("RUSTDRIVE_JOBS__MAX_ATTEMPTS", &max_attempts.to_string());
        Some(Self {
            cluster,
            issuer,
            clamd,
            _dir: dir,
        })
    }

    fn member(&self, node: &Node) -> Client {
        let token = self
            .issuer
            .member_token("jobs-member", ORG, Duration::from_hours(1));
        Client::new(&node.url()).unwrap().with_token(token)
    }

    fn admin(&self, node: &Node) -> Client {
        let token = self
            .issuer
            .admin_token("jobs-admin", ORG, Duration::from_hours(1));
        Client::new(&node.url()).unwrap().with_token(token)
    }

    /// A worker node, once its observability listener reports it ready.
    async fn worker(&self) -> Node {
        let node = self.cluster.spawn("worker", &[]);
        node.readiness(200, Duration::from_secs(30)).await;
        node
    }

    /// One `psql` answer on the cluster's database.
    fn query(&self, sql: &str) -> String {
        let out = Command::new("psql")
            .arg(self.cluster.database_url())
            .args(["-XtAc", sql])
            .output()
            .expect("psql is needed");
        assert!(out.status.success(), "{sql}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// The `virus_scan` job's state, attempts and node.
    fn scan_job(&self) -> (String, u32, String) {
        let row = self.query(
            "SELECT state || '|' || attempts || '|' || (payload->>'node') FROM jobs \
             WHERE kind = 'virus_scan'",
        );
        let mut parts = row.split('|');
        let mut next = || {
            parts
                .next()
                .unwrap_or_else(|| panic!("no scan job: {row:?}"))
        };
        (
            next().to_owned(),
            next().parse().unwrap(),
            next().to_owned(),
        )
    }

    /// How often `kind` was written for `node`.
    fn events(&self, kind: &str, node: &str) -> u32 {
        let sql =
            format!("SELECT count(*) FROM events WHERE kind = '{kind}' AND node_id = '{node}'");
        self.query(&sql).parse().unwrap()
    }

    fn quarantined(&self, node: &str) -> bool {
        self.query(&format!(
            "SELECT quarantined FROM nodes WHERE id = '{node}'"
        )) == "t"
    }
}

/// Uploads a file through a new file request of the member's, anonymously; its `virus_scan`
/// job is then queued.
async fn upload_through_a_request(member: &Client, node: &Node) {
    let drives = member.list_drives(&PageQuery::default()).await.unwrap();
    let root = drives
        .drives
        .iter()
        .find(|d| d.kind == DriveKind::Personal)
        .expect("a personal drive")
        .root_id;
    let folder = CreateFileRequest {
        name: "inbox".into(),
        parent_id: root,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    let folder = member.create_file(&folder, None).await.unwrap().id;
    let request = CreateFileRequestRequest {
        title: "Reports".into(),
        instructions: None,
        max_file_bytes: None,
        max_files: None,
        max_total_bytes: None,
        allowed_mime_types: Vec::new(),
        require_sign_in: false,
        expires_at: None,
    };
    let created = member.create_file_request(folder, &request).await.unwrap();
    let query = RequestUploadQuery {
        name: "report.txt".into(),
        uploader_name: Some("Uploader".into()),
    };
    let body = "quarterly numbers\n".repeat(16 * 1024);
    Client::new(&node.url())
        .unwrap()
        .upload_to_file_request(&created.token, &query, body)
        .await
        .unwrap();
}

/// Waits up to `within` for `done`.
async fn until(within: Duration, what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < within, "{what} within {within:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_killed_mid_run_reruns_after_its_lease_and_takes_effect_once() {
    let Some(env) = Env::new(Verdict::Hold, 5).await else {
        return;
    };
    let api = env.cluster.start("api").await;
    let mut first = env.worker().await;
    upload_through_a_request(&env.member(&api), &api).await;

    // The first worker is mid-scan: clamd has the content and holds its answer.
    until(Duration::from_secs(30), "the first scan", || {
        env.clamd.scans().len() == 1
    })
    .await;
    let (state, attempts, node) = env.scan_job();
    assert_eq!((state.as_str(), attempts), ("running", 1));
    first.kill();
    let killed = Instant::now();
    env.clamd.set(Verdict::Clean);
    let _second = env.worker().await;

    until(LEASE * 4, "the rerun", || env.scan_job().0 == "succeeded").await;
    let scans = env.clamd.scans();
    assert_eq!(scans.len(), 2, "one scan per attempt");
    // The lease was renewed at most a third of it before the kill.
    let waited = scans[1].duration_since(killed);
    assert!(
        waited >= LEASE * 2 / 3,
        "rerun after {waited:?}, before the lease expired"
    );
    assert_eq!(env.scan_job().1, 2, "the second attempt succeeded");
    assert!(!env.quarantined(&node), "released");
    assert_eq!(env.events("file.created", &node), 1, "released once");
    assert_eq!(env.events("file_request.upload_received", &node), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn exhausted_retries_dead_letter_and_an_admin_requeues_on_any_node() {
    let Some(env) = Env::new(Verdict::Drop, 2).await else {
        return;
    };
    let (a, b) = (
        env.cluster.start("api").await,
        env.cluster.start("api").await,
    );
    let _worker = env.worker().await;
    upload_through_a_request(&env.member(&a), &a).await;

    // Two attempts, the second after the first backoff (10 s).
    until(Duration::from_secs(60), "the dead letter", || {
        env.scan_job().0 == "dead"
    })
    .await;
    let (_, attempts, node) = env.scan_job();
    assert_eq!(attempts, 2);
    assert!(env.quarantined(&node), "nothing unscanned is released");

    let dead = ListJobsQuery {
        state: Some(JobState::Dead),
        ..ListJobsQuery::default()
    };
    // Every API node lists it to the admin; a member is refused with 403 on each.
    for node in [&a, &b] {
        let listed = env.admin(node).list_jobs(&dead).await.unwrap().jobs;
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(
            (listed[0].kind.as_str(), listed[0].attempts),
            ("virus_scan", 2)
        );
        assert!(listed[0].last_error.is_some());
        let err = env.member(node).list_jobs(&dead).await.unwrap_err();
        assert_eq!(err.status(), Some(403), "{err:?}");
        let err = env
            .member(node)
            .requeue_job(listed[0].id)
            .await
            .unwrap_err();
        assert_eq!(err.status(), Some(403), "{err:?}");
    }
    let job = env.admin(&a).list_jobs(&dead).await.unwrap().jobs[0].id;

    env.clamd.set(Verdict::Clean);
    let requeued = env.admin(&b).requeue_job(job).await.unwrap();
    assert_eq!(requeued.state, JobState::Queued);
    until(Duration::from_secs(30), "the requeued run", || {
        env.scan_job().0 == "succeeded"
    })
    .await;
    assert!(!env.quarantined(&node));
    assert_eq!(env.events("file.created", &node), 1);
    assert!(
        env.admin(&a)
            .list_jobs(&dead)
            .await
            .unwrap()
            .jobs
            .is_empty()
    );
    // The requeue is audited.
    let requeues = env.query("SELECT count(*) FROM events WHERE kind = 'admin.job_requeued'");
    assert_eq!(requeues, "1");
}
