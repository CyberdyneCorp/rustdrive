//! Runs the real `rustdrive` binary. Cases that need services read:
//! `RUSTDRIVE_TEST_DATABASE_URL` (Postgres, role may create databases) and
//! `RUSTDRIVE_CONFORMANCE_ENDPOINT` (S3 store with the dev credentials). They skip when unset.
//! The bucket is created by the tests, so an empty store works.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::HashMap;
use std::net::TcpListener as StdListener;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");

fn run(args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(BIN)
        .args(args)
        .env_clear()
        .envs(env.iter().copied())
        .output()
        .expect("run rustdrive")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn unknown_role_fails_before_binding() {
    let out = run(&["serve", "--role", "api,ftp"], &[]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(err.contains("ftp") && err.contains("api, s3, dav"), "{err}");
}

#[test]
fn empty_role_list_fails() {
    let out = run(&["serve", "--role", ""], &[]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no role given"), "{}", stderr(&out));
}

/// Task 1.1: the sites role refuses to start without `sites.domain` (it has no default), and
/// needs the database and blob storage but no identity settings.
#[test]
fn the_sites_role_needs_its_domain() {
    let out = run(&["serve", "--role", "sites"], &[]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("sites.domain") && err.contains("database.url"),
        "{err}"
    );
    assert!(!err.contains("identity.issuer"), "{err}");
}

#[test]
fn missing_setting_is_named_and_no_secret_printed() {
    let out = run(
        &["serve", "--role", "api"],
        &[("RUSTDRIVE_BLOB__SECRET_ACCESS_KEY", "s3-hunter2")],
    );
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("database.url") && err.contains("identity.issuer"),
        "{err}"
    );
    assert!(!err.contains("hunter2"), "{err}");
}

#[test]
fn version_prints() {
    let out = run(&["version"], &[]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("rustdrive "));
}

#[test]
fn openapi_prints_the_committed_document() {
    let out = run(&["openapi"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let committed = include_str!("../../../../openapi/rustdrive.json");
    assert_eq!(String::from_utf8_lossy(&out.stdout), committed);
}

#[test]
fn key_commands_need_the_database_url() {
    for args in [
        &["admin", "keys", "rotate", "--tenant", "org-a"][..],
        &["admin", "keys", "status", "--tenant", "org-a"][..],
        &["admin", "keys", "abort", "--tenant", "org-a"][..],
        &[
            "admin",
            "keys",
            "shred",
            "--tenant",
            "org-a",
            "--version-id",
            "v",
        ][..],
    ] {
        let out = run(args, &[]);
        assert!(!out.status.success(), "{args:?}");
        assert!(stderr(&out).contains("database.url"), "{}", stderr(&out));
    }
    let out = run(
        &["admin", "keys", "shred", "--tenant", "org-a", "--all"],
        &[],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--confirm"), "{}", stderr(&out));
}

#[test]
fn audit_verify_needs_the_database_url() {
    let out = run(&["admin", "audit", "verify", "--tenant", "org-a"], &[]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("database.url"), "{}", stderr(&out));
}

// ---- cases with services ----

/// A test's database, dropped (with its connections) when the test ends, pass or fail.
/// Declare it before any `Server` using it, so the server is killed first.
struct TestDb {
    admin_url: String,
    url: String,
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let (_, name) = self.url.rsplit_once('/').unwrap();
        // `name` comes from `fresh_database`: a fixed prefix plus digits and underscores.
        let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
        let _ = Command::new("psql")
            .arg(&self.admin_url)
            .args(["-q", "-c", &sql])
            .status();
    }
}

fn fresh_database() -> Option<TestDb> {
    // The clock alone can repeat between tests started together; add pid and a counter.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_proc_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    );
    let status = Command::new("psql")
        .arg(&admin)
        .args(["-q", "-c", &format!("CREATE DATABASE {name}")])
        .status()
        .expect("psql is needed for process tests");
    assert!(status.success(), "create database");
    let (base, _) = admin.rsplit_once('/').unwrap();
    let url = format!("{base}/{name}");
    Some(TestDb {
        admin_url: admin,
        url,
    })
}

/// A port no other call of this test binary was given (see `support::node::free_port`).
fn free_port() -> u16 {
    static GIVEN: std::sync::Mutex<std::collections::BTreeSet<u16>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut given = GIVEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        let port = StdListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        if given.insert(port) {
            return port;
        }
    }
}

/// Switches for the stub issuer. While `slow` is set it answers after `SLOW_DISCOVERY`, which
/// makes `/readyz` a slow request; `slow_hit` records that such a request reached it.
#[derive(Default)]
struct IssuerControl {
    slow: AtomicBool,
    slow_hit: AtomicBool,
}

/// A stub issuer serving a discovery document, on its own runtime thread.
fn stub_issuer(control: Arc<IssuerControl>) -> String {
    let port = free_port();
    let base = format!("http://127.0.0.1:{port}");
    let issuer = base.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let doc: HashMap<&str, String> = [("issuer", issuer)].into();
            let app = axum::Router::new().route(
                "/.well-known/openid-configuration",
                axum::routing::get(move || async move {
                    if control.slow.load(Ordering::SeqCst) {
                        control.slow_hit.store(true, Ordering::SeqCst);
                        tokio::time::sleep(SLOW_DISCOVERY).await;
                    }
                    axum::Json(doc)
                }),
            );
            let l = tokio::net::TcpListener::bind(("127.0.0.1", port))
                .await
                .unwrap();
            axum::serve(l, app).await.unwrap();
        });
    });
    base
}

/// Below the default 2 s probe timeout, so the slow request still succeeds.
const SLOW_DISCOVERY: Duration = Duration::from_millis(1500);

/// A local KMS key for the served roles, which check the KMS for readiness (phase 7, S10).
/// One per test process, kept for its lifetime.
fn kms_key_file() -> &'static str {
    use std::os::unix::fs::PermissionsExt as _;
    static KEY: std::sync::OnceLock<(tempfile::TempDir, String)> = std::sync::OnceLock::new();
    &KEY.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        std::fs::write(&path, format!("{}\n", "cd".repeat(32))).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let path = path.to_str().unwrap().to_owned();
        (dir, path)
    })
    .1
}

fn service_env(db: &str, s3: &str, issuer: &str, port: u16) -> Vec<(String, String)> {
    let metrics = format!("127.0.0.1:{}", free_port());
    [
        ("RUSTDRIVE_KMS__LOCAL_KEY_FILE", kms_key_file()),
        ("RUSTDRIVE_DATABASE__URL", db),
        ("RUSTDRIVE_BLOB__ENDPOINT", s3),
        ("RUSTDRIVE_BLOB__ALLOW_HTTP", "true"),
        ("RUSTDRIVE_BLOB__BUCKET", BUCKET),
        ("RUSTDRIVE_BLOB__ACCESS_KEY_ID", "rustdrive"),
        ("RUSTDRIVE_BLOB__SECRET_ACCESS_KEY", "rustdrive-dev-secret"),
        ("RUSTDRIVE_IDENTITY__ISSUER", issuer),
        ("RUSTDRIVE_SHUTDOWN__READINESS_GRACE_SECONDS", "2"),
        ("RUSTDRIVE_SHUTDOWN__DRAIN_SECONDS", "5"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .chain([
        (
            "RUSTDRIVE_API__LISTEN".to_owned(),
            format!("127.0.0.1:{port}"),
        ),
        ("RUSTDRIVE_OBSERVABILITY__METRICS_ADDR".to_owned(), metrics),
    ])
    .collect()
}

const BUCKET: &str = "rustdrive-conformance";

fn services() -> Option<(TestDb, String)> {
    let s3 = std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT").ok()?;
    let db = fresh_database()?;
    ensure_bucket(&s3);
    Some((db, s3))
}

/// Creates the test bucket: a fresh store (as in CI) has none, and `/readyz` would fail on it.
fn ensure_bucket(endpoint: &str) {
    let store = rustdrive_rustfs::S3BlobStore::new(&rustdrive_rustfs::S3Settings {
        endpoint: endpoint.to_owned(),
        region: "us-east-1".to_owned(),
        bucket: BUCKET.to_owned(),
        access_key_id: "rustdrive".to_owned(),
        secret_access_key: "rustdrive-dev-secret".to_owned(),
        force_path_style: true,
        allow_http: true,
    })
    .expect("blob settings");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(store.ensure_bucket())
        .expect("create test bucket");
}

/// A running `rustdrive` that is killed when dropped, so a failed assertion cannot leave it
/// behind (an orphaned server kept CI's test job from ever finishing).
struct Server(Child);

impl Server {
    fn id(&self) -> u32 {
        self.0.id()
    }

    fn wait(mut self) -> std::process::ExitStatus {
        self.0.wait().unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn spawn(args: &[&str], env: &[(String, String)]) -> Server {
    let child = Command::new(BIN)
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn rustdrive");
    Server(child)
}

/// Every request is bounded, so a stuck server fails the test instead of hanging it.
fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

fn readyz(port: u16) -> Option<(u16, String)> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let res = http()
            .get(format!("http://127.0.0.1:{port}/readyz"))
            .send()
            .await
            .ok()?;
        let code = res.status().as_u16();
        Some((code, res.text().await.ok()?))
    })
}

fn wait_for(port: u16, code: u16, timeout: Duration) -> String {
    let start = Instant::now();
    loop {
        if let Some((c, body)) = readyz(port)
            && c == code
        {
            return body;
        }
        assert!(start.elapsed() < timeout, "readyz never returned {code}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn migrate_twice_then_serve_ready_then_drain_on_sigterm() {
    let Some((db, s3)) = services() else { return };
    let control = Arc::new(IssuerControl::default());
    let issuer = stub_issuer(control.clone());
    let port = free_port();
    let env = service_env(&db.url, &s3, &issuer, port);
    let env_ref: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

    // Schema behind: serve refuses to start.
    let out = run(&["serve", "--role", "api"], &env_ref);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("rustdrive migrate"),
        "{}",
        stderr(&out)
    );

    // Migrate is idempotent.
    assert!(run(&["migrate"], &env_ref).status.success());
    let second = run(&["migrate"], &env_ref);
    assert!(second.status.success());
    assert!(
        stderr(&second).contains("nothing applied"),
        "{}",
        stderr(&second)
    );

    let child = spawn(&["serve", "--role", "api,worker"], &env);
    let body = wait_for(port, 200, Duration::from_secs(15));
    assert!(body.contains("\"ready\""), "{body}");
    check_metrics_and_api_contract(&env, port);

    // Start a slow request, then send SIGTERM while it is in flight.
    control.slow.store(true, Ordering::SeqCst);
    let in_flight = std::thread::spawn(move || readyz(port));
    let start = Instant::now();
    while !control.slow_hit.load(Ordering::SeqCst) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "slow request never arrived"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    let body = wait_for(port, 503, Duration::from_secs(2));
    assert!(body.contains("draining"), "{body}");

    // The request that started before SIGTERM completes normally.
    let (code, body) = in_flight
        .join()
        .unwrap()
        .expect("in-flight request completed");
    assert_eq!(code, 200, "{body}");

    let status = child.wait();
    assert!(status.success(), "exit status {status}");
}

/// `/metrics` answers on its own listener, and `/v1` answers problem+json without a token.
fn check_metrics_and_api_contract(env: &[(String, String)], port: u16) {
    let metrics = &env
        .iter()
        .find(|(k, _)| k == "RUSTDRIVE_OBSERVABILITY__METRICS_ADDR")
        .unwrap()
        .1;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let res = reqwest::get(format!("http://{metrics}/metrics"))
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 200);
        let res = reqwest::get(format!("http://127.0.0.1:{port}/v1/drives"))
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 401);
        let body: serde_json::Value = res.json().await.unwrap();
        assert_eq!(body["code"], "unauthenticated");
    });
}

/// Task 1.1: with `sites.domain` set the sites role starts on `sites.listen`, reports ready
/// and answers 404 to site requests until the role's lookups land (W2-SITES-ROLE).
#[test]
fn the_sites_role_starts_with_its_domain() {
    let Some((db, s3)) = services() else { return };
    let issuer = stub_issuer(Arc::default());
    let api_port = free_port();
    let mut env = service_env(&db.url, &s3, &issuer, api_port);
    let env_ref: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    assert!(run(&["migrate"], &env_ref).status.success());
    let port = free_port();
    env.push(("RUSTDRIVE_SITES__DOMAIN".into(), "sites.localhost".into()));
    env.push((
        "RUSTDRIVE_SITES__LISTEN".into(),
        format!("127.0.0.1:{port}"),
    ));
    let child = spawn(&["serve", "--role", "sites"], &env);
    let body = wait_for(port, 200, Duration::from_secs(15));
    assert!(body.contains("\"ready\""), "{body}");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (status, cookie) = rt.block_on(async {
        let res = http()
            .get(format!("http://127.0.0.1:{port}/index.html"))
            .header("host", "blog.sites.localhost")
            .send()
            .await
            .unwrap();
        (
            res.status().as_u16(),
            res.headers().contains_key("set-cookie"),
        )
    });
    assert_eq!(status, 404);
    assert!(!cookie, "the sites role never sets cookies");
    Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(child.wait().success());
}

#[test]
fn database_down_reports_not_ready_but_alive() {
    let Some((_, s3)) = services() else { return };
    let issuer = stub_issuer(Arc::default());
    let port = free_port();
    let env = service_env("postgres://nobody:pw@127.0.0.1:1/none", &s3, &issuer, port);
    let child = spawn(&["serve", "--role", "api"], &env);
    let body = wait_for(port, 503, Duration::from_secs(15));
    assert!(body.contains("\"failing\":[\"database\"]"), "{body}");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let alive = rt.block_on(async {
        http()
            .get(format!("http://127.0.0.1:{port}/healthz"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    });
    assert_eq!(alive, 200);
    drop(child);
}

#[test]
fn audit_verify_reports_on_a_tenant_chain() {
    let Some(db) = fresh_database() else { return };
    let env = [("RUSTDRIVE_DATABASE__URL", db.url.as_str())];
    assert!(run(&["migrate"], &env).status.success());
    let seed = "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id,
                    convergence_secret_wrapped, locator_secret_wrapped, object_secret_wrapped)
                VALUES (gen_random_uuid(), 'org-a', 'Org', 'a', 'k', '\\x00', '\\x00', '\\x00')";
    let status = Command::new("psql")
        .arg(&db.url)
        .args(["-q", "-c", seed])
        .status()
        .unwrap();
    assert!(status.success(), "seed tenant");

    let out = run(&["admin", "audit", "verify", "--tenant", "org-a"], &env);
    assert!(out.status.success(), "{}", stderr(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("audit chain of tenant org-a: OK\n"),
        "{stdout}"
    );

    let out = run(&["admin", "audit", "verify", "--tenant", "org-b"], &env);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no tenant"), "{}", stderr(&out));
}

/// Rotation and tenant shredding through the CLI. The seeded KEK is never unwrapped (the
/// tenant has no blobs), so its bytes need not come from this KMS.
#[test]
fn admin_keys_rotate_status_abort_and_shred_a_tenant() {
    use std::os::unix::fs::PermissionsExt as _;

    let Some(db) = fresh_database() else { return };
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir.path().join("master.key");
    std::fs::write(&key_file, format!("{}\n", "ab".repeat(32))).unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let key_file = key_file.to_str().unwrap();
    let env = [
        ("RUSTDRIVE_DATABASE__URL", db.url.as_str()),
        ("RUSTDRIVE_KMS__LOCAL_KEY_FILE", key_file),
    ];
    assert!(run(&["migrate"], &env).status.success());
    let seed = "WITH t AS (
                  INSERT INTO tenants (id, org_id, name, short_id, kms_key_id,
                      convergence_secret_wrapped, locator_secret_wrapped, object_secret_wrapped)
                  VALUES (gen_random_uuid(), 'org-a', 'Org', 'a', 'rustdrive-master',
                          '\\x00', '\\x00', '\\x00')
                  RETURNING id)
                INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state)
                SELECT id, 1, '\\x01', 'rustdrive-master', 'active' FROM t";
    let status = Command::new("psql")
        .arg(&db.url)
        .args(["-q", "-c", seed])
        .status()
        .unwrap();
    assert!(status.success(), "seed tenant");
    let keys = |args: &[&str]| {
        let out = run(&[&["admin", "keys"][..], args].concat(), &env);
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let started = keys(&["rotate", "--tenant", "org-a"]);
    assert!(started.contains(": v1 -> v2, running, 0 DEKs"), "{started}");
    let status = keys(&["status", "--tenant", "org-a"]);
    assert!(status.starts_with("tenant org-a: active KEK v2, cipher xchacha20poly1305\n"));

    let aborted = keys(&["abort", "--tenant", "org-a"]);
    assert!(aborted.contains(": v1 -> v2, failed, 0 DEKs"), "{aborted}");
    assert!(
        aborted.contains("error: aborted by operator:cli\n"),
        "{aborted}"
    );
    let abort = ["admin", "keys", "abort", "--tenant", "org-a"];
    assert_fails_with(&abort, &env, "no running rotation");
    let started = keys(&["rotate", "--tenant", "org-a"]);
    assert!(started.contains(": v2 -> v3, running"), "{started}");

    let shredded = keys(&["shred", "--tenant", "org-a", "--all", "--confirm", "org-a"]);
    assert_eq!(shredded, "tenant org-a: shredded every KEK\n");
    let status = keys(&["status", "--tenant", "org-a"]);
    assert!(status.contains("active KEK v4"), "{status}");
    assert!(
        status.contains("failed") && status.contains("error: "),
        "{status}"
    );

    let unknown = ["admin", "keys", "status", "--tenant", "org-b"];
    assert_fails_with(&unknown, &env, "no tenant");
    let shred_other = [
        "admin",
        "keys",
        "shred",
        "--tenant",
        "org-a",
        "--all",
        "--confirm",
        "org-b",
    ];
    assert_fails_with(&shred_other, &env, "--confirm");
}

/// Runs `args`, expecting failure with `needle` in stderr.
fn assert_fails_with(args: &[&str], env: &[(&str, &str)], needle: &str) {
    let out = run(args, env);
    assert!(!out.status.success(), "{args:?}");
    assert!(stderr(&out).contains(needle), "{}", stderr(&out));
}

#[test]
fn help_lists_the_client_commands() {
    let out = run(&["--help"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let help = String::from_utf8_lossy(&out.stdout);
    for command in [
        "serve", "login", "logout", "whoami", "ls", "cp", "mv", "rm", "share", "link", "request",
        "meta", "changes", "sync", "audit",
    ] {
        assert!(help.contains(&format!("  {command} ")), "{command}: {help}");
    }
    assert!(
        help.contains("--server") && help.contains("--json"),
        "{help}"
    );
}

#[test]
fn client_commands_need_no_server_config() {
    // `database.url` and friends are unset: a client command must not load the server config.
    // Without a session it exits 3 (not authenticated), naming `login`.
    let out = run(&["ls"], &[]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("rustdrive login"), "{}", stderr(&out));
    let out = run(&["mv", "not-remote", "drive:/b"], &[]);
    assert_eq!(out.status.code(), Some(2), "usage errors exit 2");
}
