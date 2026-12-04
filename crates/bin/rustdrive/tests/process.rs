//! Runs the real `rustdrive` binary. Cases that need services read:
//! `RUSTDRIVE_TEST_DATABASE_URL` (Postgres, role may create databases) and
//! `RUSTDRIVE_CONFORMANCE_ENDPOINT` (S3 store with the dev credentials). They skip when unset.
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

#[test]
fn later_phase_role_is_unavailable() {
    let out = run(&["serve", "--role", "mcp"], &[]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(err.contains("mcp") && err.contains("phase 4b"), "{err}");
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
fn admin_commands_exist_but_are_not_implemented_yet() {
    for args in [
        &["admin", "keys", "rotate", "--tenant", "org-a"][..],
        &[
            "admin",
            "keys",
            "shred",
            "--tenant",
            "org-a",
            "--version-id",
            "v",
        ][..],
        &[
            "admin", "audit", "verify", "--tenant", "org-a", "--from", "5",
        ][..],
    ] {
        let out = run(args, &[]);
        assert!(!out.status.success(), "{args:?}");
        assert!(stderr(&out).contains("not implemented"), "{}", stderr(&out));
    }
    let out = run(
        &["admin", "keys", "shred", "--tenant", "org-a", "--all"],
        &[],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--confirm"), "{}", stderr(&out));
}

// ---- cases with services ----

fn fresh_database() -> Option<String> {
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
    Some(format!("{base}/{name}"))
}

fn free_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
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

fn service_env(db: &str, s3: &str, issuer: &str, port: u16) -> Vec<(String, String)> {
    let metrics = format!("127.0.0.1:{}", free_port());
    [
        ("RUSTDRIVE_DATABASE__URL", db),
        ("RUSTDRIVE_BLOB__ENDPOINT", s3),
        ("RUSTDRIVE_BLOB__ALLOW_HTTP", "true"),
        ("RUSTDRIVE_BLOB__BUCKET", "rustdrive-conformance"),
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

fn services() -> Option<(String, String)> {
    let db = fresh_database()?;
    let s3 = std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT").ok()?;
    Some((db, s3))
}

fn spawn(args: &[&str], env: &[(String, String)]) -> Child {
    Command::new(BIN)
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rustdrive")
}

fn readyz(port: u16) -> Option<(u16, String)> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let res = reqwest::get(format!("http://127.0.0.1:{port}/readyz"))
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
    let env = service_env(&db, &s3, &issuer, port);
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

    let mut child = spawn(&["serve", "--role", "api,worker"], &env);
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

    let status = child.wait().unwrap();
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

#[test]
fn database_down_reports_not_ready_but_alive() {
    let Some((_, s3)) = services() else { return };
    let issuer = stub_issuer(Arc::default());
    let port = free_port();
    let env = service_env("postgres://nobody:pw@127.0.0.1:1/none", &s3, &issuer, port);
    let mut child = spawn(&["serve", "--role", "api"], &env);
    let body = wait_for(port, 503, Duration::from_secs(15));
    assert!(body.contains("\"failing\":[\"database\"]"), "{body}");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let alive = rt.block_on(async {
        reqwest::get(format!("http://127.0.0.1:{port}/healthz"))
            .await
            .unwrap()
            .status()
            .as_u16()
    });
    assert_eq!(alive, 200);
    child.kill().unwrap();
    let _ = child.wait();
}
