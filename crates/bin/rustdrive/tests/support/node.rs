//! Real `rustdrive` nodes sharing one database, one S3 bucket, one master key and the test
//! issuer, so any node can continue another's work.

use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");
const BUCKET: &str = "rustdrive-nodes";
const ACCESS_KEY: &str = "rustdrive";
const SECRET_KEY: &str = "rustdrive-dev-secret";

/// A port no other call of this test binary was given. The kernel may hand a port released a
/// moment ago to the next `bind(0)`, so two parallel tests could otherwise both get it before
/// either node binds it, and one test would talk to the other's node.
pub fn free_port() -> u16 {
    static GIVEN: std::sync::Mutex<std::collections::BTreeSet<u16>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut given = GIVEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("free port")
            .port();
        if given.insert(port) {
            return port;
        }
    }
}

/// A database of its own on the server `RUSTDRIVE_TEST_DATABASE_URL` names (its role may
/// create databases). Needs `psql`.
pub fn fresh_database(admin_url: &str) -> String {
    // The counter tells apart tests of one binary that start within the clock's resolution.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let name = format!(
        "rd_nodes_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after 1970")
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let status = Command::new("psql")
        .arg(admin_url)
        .args(["-q", "-c", &format!("CREATE DATABASE {name}")])
        .status()
        .expect("psql is needed");
    assert!(status.success(), "create database {name}");
    let (base, _) = admin_url
        .rsplit_once('/')
        .expect("database URL with a name");
    format!("{base}/{name}")
}

/// A database from [`fresh_database`], dropped (with its connections) when this is dropped,
/// pass or fail.
#[derive(Debug)]
pub struct TestDatabase {
    admin_url: String,
    pub url: String,
}

impl TestDatabase {
    pub fn new(admin_url: &str) -> Self {
        Self {
            admin_url: admin_url.to_owned(),
            url: fresh_database(admin_url),
        }
    }

    /// A copy of the database at `source`, as a backup taken now restores to. Nobody may be
    /// connected to it; a stopped node's last connections get a moment to close.
    pub fn copy_of(admin_url: &str, source: &str) -> Self {
        let copy = Self::new(admin_url);
        let name = |url: &str| url.rsplit_once('/').expect("a name").1.to_owned();
        let (to, from) = (name(&copy.url), name(source));
        let run = |sql: &str| {
            let out = Command::new("psql")
                .args([admin_url, "-XAtq", "-v", "ON_ERROR_STOP=1", "-c", sql])
                .output()
                .expect("psql is needed");
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            if out.status.success() {
                Ok(())
            } else {
                Err(stderr)
            }
        };
        run(&format!("DROP DATABASE {to}")).expect("drop the empty database");
        let create = format!("CREATE DATABASE {to} TEMPLATE {from}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Err(err) = run(&create) {
            assert!(Instant::now() < deadline, "{create}: {err}");
            std::thread::sleep(Duration::from_millis(200));
        }
        copy
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        let (_, name) = self.url.rsplit_once('/').expect("database URL with a name");
        // `name` comes from `fresh_database`: a fixed prefix plus digits and underscores.
        let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
        let _ = Command::new("psql")
            .arg(&self.admin_url)
            .args(["-q", "-c", &sql])
            .status();
    }
}

/// What every node of a cluster shares, its database included. The database is dropped with
/// the cluster; nodes are started from it, so a test drops (kills) them before it.
#[derive(Debug)]
pub struct Cluster {
    env: Vec<(String, String)>,
    database: TestDatabase,
}

impl Cluster {
    /// Creates the bucket, writes a master key into `dir`, and migrates `database`.
    pub async fn new(database: TestDatabase, s3_endpoint: &str, issuer: &str, dir: &Path) -> Self {
        ensure_bucket(s3_endpoint).await;
        Self::configured(database, s3_endpoint, issuer, dir)
    }

    /// The same without an object store: the blob settings name an address where nothing
    /// listens, so `blob_store` fails readiness, but requests that touch no content (listing
    /// drives, provisioning a tenant) are served. For tests that need only PostgreSQL.
    pub fn without_object_store(database: TestDatabase, issuer: &str, dir: &Path) -> Self {
        let nowhere = format!("http://127.0.0.1:{}", free_port());
        Self::configured(database, &nowhere, issuer, dir)
    }

    /// Writes a master key into `dir` and migrates `database`.
    fn configured(database: TestDatabase, s3_endpoint: &str, issuer: &str, dir: &Path) -> Self {
        let key_file = write_master_key(dir);
        let env = [
            ("RUSTDRIVE_DATABASE__URL", database.url.as_str()),
            ("RUSTDRIVE_BLOB__ENDPOINT", s3_endpoint),
            ("RUSTDRIVE_BLOB__ALLOW_HTTP", "true"),
            ("RUSTDRIVE_BLOB__BUCKET", BUCKET),
            ("RUSTDRIVE_BLOB__ACCESS_KEY_ID", ACCESS_KEY),
            ("RUSTDRIVE_BLOB__SECRET_ACCESS_KEY", SECRET_KEY),
            ("RUSTDRIVE_IDENTITY__ISSUER", issuer),
            ("RUSTDRIVE_IDENTITY__AUDIENCE", super::issuer::AUDIENCE),
            (
                "RUSTDRIVE_IDENTITY__ROLES_CLIENT_ID",
                super::issuer::ROLES_CLIENT,
            ),
            ("RUSTDRIVE_KMS__LOCAL_KEY_FILE", &key_file),
            ("RUSTDRIVE_API__SIGNING_KEY", &"s".repeat(32)),
            ("RUSTDRIVE_LOG__LEVEL", "warn"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let cluster = Self { env, database };
        let status = cluster.command(&["migrate"]).status().expect("run migrate");
        assert!(status.success(), "migrate failed");
        cluster
    }

    pub fn database_url(&self) -> &str {
        &self.database.url
    }

    /// Sets `key` for every node started afterwards (an authorization backend, say).
    pub fn set(&mut self, key: &str, value: &str) {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.to_owned(), value.to_owned()));
    }

    /// Removes `key` for every node started afterwards (to configure shards instead of
    /// `database.url`, say).
    pub fn unset(&mut self, key: &str) {
        self.env.retain(|(k, _)| k != key);
    }

    /// Starts a node with `roles` and waits until it is ready.
    pub async fn start(&self, roles: &str) -> Node {
        let port = free_port();
        let metrics = format!("127.0.0.1:{}", free_port());
        let child = self
            .command(&["serve", "--role", roles])
            .env("RUSTDRIVE_API__LISTEN", format!("127.0.0.1:{port}"))
            .env("RUSTDRIVE_OBSERVABILITY__METRICS_ADDR", &metrics)
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn rustdrive");
        let node = Node {
            child,
            port,
            metrics,
        };
        node.wait_ready().await;
        node
    }

    /// Starts a `sites` node, listening on `sites.listen`, and waits until it is ready.
    pub async fn start_sites(&self) -> Node {
        let port = free_port();
        let metrics = format!("127.0.0.1:{}", free_port());
        let child = self
            .command(&["serve", "--role", "sites"])
            .env("RUSTDRIVE_SITES__LISTEN", format!("127.0.0.1:{port}"))
            .env("RUSTDRIVE_OBSERVABILITY__METRICS_ADDR", &metrics)
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn rustdrive");
        let node = Node {
            child,
            port,
            metrics,
        };
        node.wait_ready().await;
        node
    }

    /// Starts a node with `roles` and `env` on top of the cluster's settings, without waiting:
    /// [`Node::readiness`] answers on its observability listener whatever its roles.
    pub fn spawn(&self, roles: &str, env: &[(&str, String)]) -> Node {
        self.spawn_logging(roles, env, Stdio::inherit())
    }

    /// [`Cluster::spawn`], with the node's log (its stderr) written to `log`.
    pub fn spawn_logged(&self, roles: &str, env: &[(&str, String)], log: &Path) -> Node {
        let file = std::fs::File::create(log).expect("create the node's log file");
        self.spawn_logging(roles, env, Stdio::from(file))
    }

    fn spawn_logging(&self, roles: &str, env: &[(&str, String)], log: Stdio) -> Node {
        let port = free_port();
        let metrics = format!("127.0.0.1:{}", free_port());
        let child = self
            .command(&["serve", "--role", roles])
            .env("RUSTDRIVE_API__LISTEN", format!("127.0.0.1:{port}"))
            .env("RUSTDRIVE_OBSERVABILITY__METRICS_ADDR", &metrics)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("spawn rustdrive");
        Node {
            child,
            port,
            metrics,
        }
    }

    /// Runs a one-shot command (`admin ...`, say) with the cluster's configuration.
    pub fn run(&self, args: &[&str]) -> std::process::Output {
        self.command(args).output().expect("run rustdrive")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command
            .args(args)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)));
        command
    }
}

async fn ensure_bucket(endpoint: &str) {
    rustdrive_rustfs::S3BlobStore::new(&rustdrive_rustfs::S3Settings {
        endpoint: endpoint.to_owned(),
        region: "us-east-1".to_owned(),
        bucket: BUCKET.to_owned(),
        access_key_id: ACCESS_KEY.to_owned(),
        secret_access_key: SECRET_KEY.to_owned(),
        force_path_style: true,
        allow_http: true,
    })
    .expect("blob settings")
    .ensure_bucket()
    .await
    .expect("create bucket");
}

/// A local-file master key (32 random bytes as hex, readable by the owner only).
fn write_master_key(dir: &Path) -> String {
    use std::fmt::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    let path = dir.join("master.key");
    let mut bytes = [0u8; 32];
    std::io::Read::read_exact(
        &mut std::fs::File::open("/dev/urandom").expect("open /dev/urandom"),
        &mut bytes,
    )
    .expect("read /dev/urandom");
    let hex = bytes.iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    });
    std::fs::write(&path, format!("{hex}\n")).expect("write master key");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod key");
    path.to_str().expect("UTF-8 path").to_owned()
}

/// A running node, killed when dropped so a failed assertion leaves nothing behind.
#[derive(Debug)]
pub struct Node {
    child: Child,
    pub port: u16,
    metrics: String,
}

impl Node {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Kills the process at once (SIGKILL): no drain, no cleanup.
    pub fn kill(&mut self) {
        self.child.kill().expect("kill node");
        self.child.wait().expect("reap node");
    }

    /// Sends SIGTERM: the node drains and exits.
    pub fn terminate(&self) {
        let status = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success(), "kill -TERM");
    }

    /// Waits for the node to exit and returns its status.
    pub fn wait_exit(&mut self) -> std::process::ExitStatus {
        self.child.wait().expect("wait for node")
    }

    /// `GET <path>` on the observability listener (`/readyz`, `/healthz`, `/metrics`): the
    /// status and body, or `None` while nothing answers.
    pub async fn observe(&self, path: &str) -> Option<(u16, String)> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("HTTP client");
        let response = client
            .get(format!("http://{}{path}", self.metrics))
            .send()
            .await
            .ok()?;
        let status = response.status().as_u16();
        Some((status, response.text().await.ok()?))
    }

    /// Waits until the observability listener's `/readyz` answers `status`, and returns the
    /// body.
    pub async fn readiness(&self, status: u16, within: Duration) -> String {
        let start = Instant::now();
        loop {
            if let Some((got, body)) = self.observe("/readyz").await
                && got == status
            {
                return body;
            }
            assert!(
                start.elapsed() < within,
                "/readyz of the node on {} never answered {status}",
                self.metrics
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// `rustdrive_upload_bytes_total` of this node, over every interface: request-body bytes
    /// it has read.
    pub async fn upload_bytes(&self) -> u64 {
        let text = self.scrape().await;
        text.lines()
            .filter(|line| line.starts_with("rustdrive_upload_bytes_total"))
            .filter_map(|line| line.split_whitespace().last())
            .filter_map(|value| value.parse::<u64>().ok())
            .sum()
    }

    /// The value of the first series of this node's `/metrics` that starts with `series` (a
    /// name, or a name and its labels such as `name{target="replica"}`); 0 when absent.
    pub async fn metric(&self, series: &str) -> u64 {
        self.scrape()
            .await
            .lines()
            .find(|line| line.starts_with(series))
            .and_then(|line| line.split_whitespace().last())
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    }

    /// This node's `/metrics` page.
    pub async fn scrape(&self) -> String {
        reqwest::get(format!("http://{}/metrics", self.metrics))
            .await
            .and_then(reqwest::Response::error_for_status)
            .expect("metrics")
            .text()
            .await
            .expect("metrics body")
    }

    async fn wait_ready(&self) {
        let start = Instant::now();
        let url = format!("{}/readyz", self.url());
        loop {
            let last = match reqwest::get(&url).await {
                Ok(response) if response.status().is_success() => return,
                Ok(response) => {
                    let status = response.status();
                    format!("{status}: {}", response.text().await.unwrap_or_default())
                }
                Err(error) => error.to_string(),
            };
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "node on port {} never became ready; last /readyz: {last}",
                self.port
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
