//! `HooksClient` against a scripted hooks role: the run conversation, how a run ends when
//! the hooks role misbehaves, validation, and the metrics (tasks 4.4 and 5.6).

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use rustdrive_application::ErrorCode;
use rustdrive_application::fakes::FakeEgress;
use rustdrive_application::ports::{EgressResponse, HookRunner};
use rustdrive_domain::{BlockClass, HookTrigger, RunOutcome};
use rustdrive_hooks_protocol::{
    CallerMessage, FetchRequest, FetchResult, MAX_CHUNK_BYTES, WireOutcome, WireReport,
    WireTrigger, WorkerMessage,
};
use serde_json::{Value, json};
use support::{Host, Wasm, client, hello, recv, run, scripted, send};

fn host() -> Host {
    Host {
        data: Bytes::from_static(b"hello"),
        doc: Some(r#"{"seen":1}"#.into()),
    }
}

fn wasm() -> Arc<Wasm> {
    Arc::new(Wasm {
        bytes: Bytes::from(vec![7u8; MAX_CHUNK_BYTES + 10]),
        ..Wasm::default()
    })
}

/// Sends `message` and returns the answer.
async fn ask(conn: &mut support::Conn, message: WorkerMessage) -> CallerMessage {
    send(conn, message).await;
    recv(conn).await
}

/// Asks for the component and returns how many bytes arrived.
async fn take_component(conn: &mut support::Conn) -> u64 {
    let CallerMessage::Component { size } = ask(conn, WorkerMessage::NeedComponent).await else {
        panic!("expected the component");
    };
    let mut received = 0;
    while received < size {
        let CallerMessage::ComponentPart { data } = recv(conn).await else {
            panic!("expected a part");
        };
        received += data.len() as u64;
    }
    received
}

async fn metadata(conn: &mut support::Conn, namespace: &str) -> CallerMessage {
    let message = WorkerMessage::GetMetadata {
        namespace: namespace.into(),
    };
    ask(conn, message).await
}

async fn fetch(conn: &mut support::Conn, url: &str) -> FetchResult {
    let message = WorkerMessage::HttpFetch {
        request: FetchRequest {
            method: "GET".into(),
            url: url.into(),
            headers: Vec::new(),
            body: Bytes::new(),
        },
    };
    let CallerMessage::Fetched { result } = ask(conn, message).await else {
        panic!("expected a fetch result");
    };
    result
}

/// A hooks role that asks for everything a run can ask, then reports what it got.
async fn curious(mut conn: support::Conn) {
    let CallerMessage::Run {
        trigger, limits, ..
    } = hello(&mut conn).await
    else {
        panic!("expected a run");
    };
    assert_eq!(trigger, WireTrigger::PreCommit);
    assert_eq!(limits.budget_ms, 2000);
    let received = take_component(&mut conn).await;
    let chunk = ask(&mut conn, WorkerMessage::ReadChunk { offset: 1, len: 3 }).await;
    let doc = metadata(&mut conn, "hook.reader").await;
    let denied = metadata(&mut conn, "legal.secret").await;
    let blocked = fetch(&mut conn, "https://169.254.169.254/latest/meta-data").await;
    let allowed = fetch(&mut conn, "https://api.example.com/").await;
    let log = WorkerMessage::Log {
        level: 1,
        message: "done".into(),
    };
    send(&mut conn, log).await;
    let (CallerMessage::Chunk { data }, CallerMessage::Metadata { doc }) = (chunk, doc) else {
        panic!("expected a chunk and metadata");
    };
    let CallerMessage::MetadataError { message } = denied else {
        panic!("expected a metadata error");
    };
    let got = json!({
        "component": received,
        "chunk": String::from_utf8_lossy(&data),
        "doc": doc,
        "denied": message,
        "blocked": matches!(blocked, FetchResult::Error { ref class } if class == "private_address"),
        "allowed": matches!(allowed, FetchResult::Response { status: 204, .. }),
    });
    let Value::Object(metadata) = got else {
        unreachable!()
    };
    let report = WireReport {
        metadata: Some(metadata),
        labels: vec!["seen".into()],
        fuel: 42,
        duration_ms: 7,
        ..WireReport::ended(WireOutcome::Accepted)
    };
    send(&mut conn, WorkerMessage::Done { report }).await;
}

#[tokio::test]
async fn a_run_answers_every_request_and_returns_the_report() {
    let (addr, server) = scripted(curious).await;
    let egress = Arc::new(FakeEgress::default());
    egress.block_host("169.254.169.254", BlockClass::PrivateAddress);
    egress.respond(Ok(EgressResponse {
        status: 204,
        headers: Vec::new(),
        body: Bytes::new(),
    }));
    let source = wasm();

    let report = client(addr, egress.clone())
        .run(
            run(
                HookTrigger::PreCommit,
                source.clone(),
                Duration::from_secs(2),
            ),
            &host(),
        )
        .await
        .unwrap();

    server.abort();
    assert_eq!(report.outcome, RunOutcome::Accepted);
    assert_eq!(
        (report.fuel, report.duration),
        (42, Duration::from_millis(7))
    );
    assert_eq!(report.labels, ["seen"]);
    let got = Value::Object(report.metadata.unwrap());
    assert_eq!(got["component"], MAX_CHUNK_BYTES + 10);
    assert_eq!(got["chunk"], "ell");
    assert_eq!(got["doc"], r#"{"seen":1}"#);
    assert_eq!(got["denied"], "not readable");
    assert_eq!(
        got["blocked"], true,
        "the metadata address never reached the network"
    );
    assert_eq!(got["allowed"], true);
    assert_eq!(source.loads.load(Ordering::SeqCst), 1);
    let sent = egress.requests();
    assert_eq!(sent.len(), 1, "only the allowed fetch was sent");
    assert_eq!(sent[0].url, "https://api.example.com/");
}

#[tokio::test]
async fn a_cached_component_is_never_loaded() {
    let (addr, server) = scripted(|mut conn| async move {
        hello(&mut conn).await;
        let report = WireReport::ended(WireOutcome::Completed);
        send(&mut conn, WorkerMessage::Done { report }).await;
    })
    .await;
    let source = wasm();

    let report = client(addr, Arc::default())
        .run(
            run(
                HookTrigger::PostCommit,
                source.clone(),
                Duration::from_secs(1),
            ),
            &host(),
        )
        .await
        .unwrap();

    server.abort();
    assert_eq!(report.outcome, RunOutcome::Completed);
    assert_eq!(source.loads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_hooks_role_that_dies_mid_run_gives_crashed() {
    let (addr, server) = scripted(|mut conn| async move {
        hello(&mut conn).await;
        send(&mut conn, WorkerMessage::ReadChunk { offset: 0, len: 5 }).await;
        let _ = recv(&mut conn).await;
        drop(conn);
    })
    .await;

    let report = client(addr, Arc::default())
        .run(
            run(HookTrigger::PreCommit, wasm(), Duration::from_secs(2)),
            &host(),
        )
        .await
        .unwrap();

    server.abort();
    assert_eq!(report.outcome, RunOutcome::Crashed);
    assert!(report.error.unwrap().contains("closed the connection"));
}

#[tokio::test]
async fn garbage_from_the_hooks_role_gives_crashed() {
    let (addr, server) = scripted(|mut conn| async move {
        hello(&mut conn).await;
        let validated = WorkerMessage::Validated {
            world: "w".into(),
            version: "v".into(),
        };
        send(&mut conn, validated).await;
    })
    .await;

    let report = client(addr, Arc::default())
        .run(
            run(HookTrigger::PreCommit, wasm(), Duration::from_secs(2)),
            &host(),
        )
        .await
        .unwrap();

    server.abort();
    assert_eq!(report.outcome, RunOutcome::Crashed);
}

#[tokio::test]
async fn a_silent_hooks_role_gives_timeout_after_the_budget_and_grace() {
    let (addr, server) = scripted(|mut conn| async move {
        hello(&mut conn).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    })
    .await;
    let started = std::time::Instant::now();

    let report = client(addr, Arc::default())
        .run(
            run(HookTrigger::PreCommit, wasm(), Duration::from_millis(100)),
            &host(),
        )
        .await
        .unwrap();

    server.abort();
    assert_eq!(report.outcome, RunOutcome::Timeout);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn no_hooks_role_or_a_refused_hello_is_unavailable() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nobody = listener.local_addr().unwrap();
    drop(listener);
    let err = client(nobody, Arc::default())
        .run(
            run(HookTrigger::PreCommit, wasm(), Duration::from_secs(1)),
            &host(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);

    let (addr, server) = scripted(|mut conn| async move {
        let _ = recv(&mut conn).await;
        let refused = WorkerMessage::Refused {
            reason: "bad token".into(),
        };
        send(&mut conn, refused).await;
    })
    .await;
    let err = client(addr, Arc::default())
        .run(
            run(HookTrigger::PreCommit, wasm(), Duration::from_secs(1)),
            &host(),
        )
        .await
        .unwrap_err();
    server.abort();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert!(err.detail().contains("bad token"));
}

#[tokio::test]
async fn validation_sends_the_component_and_relays_the_verdict() {
    let (addr, server) = scripted(|mut conn| async move {
        let CallerMessage::Validate { size } = hello(&mut conn).await else {
            panic!("expected a validation");
        };
        let mut received = 0;
        while received < size {
            let CallerMessage::ComponentPart { data } = recv(&mut conn).await else {
                panic!("expected a part");
            };
            received += data.len() as u64;
        }
        let answer = if size == 4 {
            WorkerMessage::Validated {
                world: "upload-hook".into(),
                version: "0.1.0".into(),
            }
        } else {
            WorkerMessage::Invalid {
                mismatch: format!("{received} bytes are not a component"),
            }
        };
        send(&mut conn, answer).await;
    })
    .await;
    let hooks = client(addr, Arc::default());

    let info = hooks.validate(b"\0asm").await.unwrap();
    assert_eq!(
        (info.world.as_str(), info.wit_version.as_str()),
        ("upload-hook", "0.1.0")
    );
    let err = hooks.validate(&[1; 10]).await.unwrap_err();
    server.abort();
    assert_eq!(err.code(), ErrorCode::InvalidComponent);
    let mismatch =
        rustdrive_application::ProblemExtra::Mismatch("10 bytes are not a component".into());
    assert_eq!(err.extra(), Some(&mismatch));
}

#[tokio::test]
async fn runs_are_counted_by_outcome_with_duration_and_fuel() {
    use metrics_exporter_prometheus::PrometheusBuilder;

    let recorder = PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);
    rustdrive_hooks_client::metrics::describe();
    let (addr, server) = scripted(|mut conn| async move {
        hello(&mut conn).await;
        let report = WireReport {
            fuel: 1234,
            ..WireReport::ended(WireOutcome::Rejected)
        };
        send(&mut conn, WorkerMessage::Done { report }).await;
    })
    .await;
    let hooks = client(addr, Arc::default());
    for _ in 0..2 {
        hooks
            .run(
                run(HookTrigger::PreCommit, wasm(), Duration::from_secs(1)),
                &host(),
            )
            .await
            .unwrap();
    }
    server.abort();
    let gone = client("127.0.0.1:1".parse().unwrap(), Arc::default());
    let _ = gone
        .run(
            run(HookTrigger::PostCommit, wasm(), Duration::from_secs(1)),
            &host(),
        )
        .await;

    let text = handle.render();
    assert!(
        text.contains(r#"rustdrive_hook_runs_total{trigger="pre_commit",outcome="rejected"} 2"#),
        "{text}"
    );
    assert!(
        text.contains(r#"rustdrive_hook_fuel_consumed_total{trigger="pre_commit"} 2468"#),
        "{text}"
    );
    assert!(
        text.contains(
            r#"rustdrive_hook_run_duration_seconds{trigger="pre_commit",quantile="0.95"}"#
        ),
        "{text}"
    );
    assert!(
        text.contains(r#"rustdrive_hook_run_duration_seconds_count{trigger="pre_commit"} 2"#),
        "{text}"
    );
    assert!(
        text.contains(r#"rustdrive_hook_unavailable_total{trigger="post_commit"} 1"#),
        "{text}"
    );
}
