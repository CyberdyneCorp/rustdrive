//! Uploads through a token: subfolders, names, limits, rate limits, quarantine and the scan
//! (tasks 6.2 to 6.5).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use rustdrive_domain::{EventKind, UploadLimits};

use super::*;
use crate::error::ErrorCode;
use crate::fakes::EICAR;
use crate::ports::Clock;
use crate::usecases::changes::{self, ListChanges};

fn today(env: &Env) -> String {
    env.world.clock.now().date().to_string()
}

#[tokio::test]
async fn an_anonymous_upload_lands_quarantined_in_an_unverified_subfolder() {
    let env = env().await;
    let created = env.create("bob", pdfs(None)).await;
    let receipt = env
        .upload(&created.token, None, "report.pdf", PDF)
        .await
        .unwrap();
    assert_eq!(receipt.size, PDF.len() as u64);
    assert_eq!(receipt.uploader, None);

    let name = format!("Ann (unverified) {}", today(&env));
    let folder = env
        .subfolder(&name)
        .await
        .expect("the uploader's subfolder");
    assert_eq!(env.listed(&env.inbox).await, vec![name]);
    assert!(env.listed(&folder).await.is_empty(), "hidden until scanned");
    let state = env.world.uow.state().await;
    let file = &state.tree.nodes[&receipt.node];
    assert_eq!(file.parent, Some(folder.id));
    assert_eq!(file.mime_type.as_deref(), Some("application/pdf"));
    assert_eq!(
        file.created_by.as_str(),
        "bob",
        "the request's creator owns it"
    );
    assert!(state.tree.quarantined.contains(&receipt.node));
    let request = &state.file_requests.requests[&(env.world.tenant(), created.request.id)];
    assert_eq!((request.uploads, request.bytes), (1, receipt.size));
    drop(state);
    assert_eq!(env.scan_jobs().await.len(), 1);
}

#[tokio::test]
async fn two_uploads_by_one_signed_in_user_on_one_day_share_a_subfolder() {
    let env = env().await;
    let created = env.create("bob", UploadLimits::default()).await;
    let dave = env.ctx("dave");
    let a = env
        .upload(&created.token, Some(&dave), "a.pdf", PDF)
        .await
        .unwrap();
    let b = env
        .upload(&created.token, Some(&dave), "b.pdf", PDF)
        .await
        .unwrap();
    assert_eq!(a.uploader_name, "dave");
    let folder = env
        .subfolder(&format!("dave {}", today(&env)))
        .await
        .unwrap();
    let state = env.world.uow.state().await;
    assert_eq!(state.tree.nodes[&a.node].parent, Some(folder.id));
    assert_eq!(state.tree.nodes[&b.node].parent, Some(folder.id));
    drop(state);
    // A typed name never lands in the signed-in user's folder.
    let anon = env
        .upload(&created.token, None, "c.pdf", PDF)
        .await
        .unwrap();
    let state = env.world.uow.state().await;
    assert_ne!(state.tree.nodes[&anon.node].parent, Some(folder.id));
}

#[tokio::test]
async fn the_same_name_twice_keeps_both_files_even_while_the_first_is_quarantined() {
    let env = env().await;
    let created = env.create("bob", UploadLimits::default()).await;
    let first = env
        .upload(&created.token, None, "report.pdf", PDF)
        .await
        .unwrap();
    let second = env
        .upload(&created.token, None, "report.pdf", PDF)
        .await
        .unwrap();
    let state = env.world.uow.state().await;
    assert_eq!(state.tree.nodes[&first.node].name.as_str(), "report.pdf");
    assert_eq!(
        state.tree.nodes[&second.node].name.as_str(),
        "report (1).pdf"
    );
    drop(state);
    env.scan_all().await;
    let folder = env
        .subfolder(&format!("Ann (unverified) {}", today(&env)))
        .await
        .unwrap();
    let mut names = env.listed(&folder).await;
    names.sort();
    assert_eq!(names, vec!["report (1).pdf", "report.pdf"]);
    // A released file of that name is found directly.
    let third = env
        .upload(&created.token, None, "report.pdf", PDF)
        .await
        .unwrap();
    let state = env.world.uow.state().await;
    assert_eq!(
        state.tree.nodes[&third.node].name.as_str(),
        "report (2).pdf"
    );
}

/// Nothing of a refused upload is stored: no node, no blob, no job.
async fn assert_nothing_stored(env: &Env) {
    let state = env.world.uow.state().await;
    assert!(state.file_requests.uploads.is_empty());
    assert!(state.tree.quarantined.is_empty());
    assert!(state.blobs.blobs.is_empty(), "{:?}", state.blobs.blobs);
    drop(state);
    assert_eq!(env.scan_jobs().await.len(), 0);
    let objects = env.world.blobs.keys();
    assert!(objects.is_empty(), "stored objects: {objects:?}");
}

#[tokio::test]
async fn a_file_over_the_size_limit_is_413_and_stores_nothing() {
    let env = env().await;
    let limits = UploadLimits {
        max_file_bytes: Some(1024),
        ..UploadLimits::default()
    };
    let created = env.create("bob", limits).await;
    let mut big = PDF.to_vec();
    big.resize(1025, b' ');
    let err = env
        .upload(&created.token, None, "big.pdf", &big)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    assert_nothing_stored(&env).await;
    big.truncate(1024);
    env.upload(&created.token, None, "fits.pdf", &big)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_deployment_cap_applies_whatever_the_request_allows() {
    let mut env = env().await;
    env.world.services.settings.file_requests.max_file_bytes = 100;
    let created = env.create("bob", UploadLimits::default()).await;
    let err = env
        .upload(&created.token, None, "big.txt", &[b'a'; 101])
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    assert_nothing_stored(&env).await;
}

#[tokio::test]
async fn the_file_count_limit_is_413() {
    let env = env().await;
    let created = env.create("bob", pdfs(Some(2))).await;
    env.upload(&created.token, None, "1.pdf", PDF)
        .await
        .unwrap();
    env.upload(&created.token, None, "2.pdf", PDF)
        .await
        .unwrap();
    let err = env
        .upload(&created.token, None, "3.pdf", PDF)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    assert_eq!(env.scan_jobs().await.len(), 2);
}

#[tokio::test]
async fn the_total_size_limit_is_413() {
    let env = env().await;
    let limits = UploadLimits {
        max_total_bytes: Some(PDF.len() as u64 * 2 - 1),
        ..UploadLimits::default()
    };
    let created = env.create("bob", limits).await;
    env.upload(&created.token, None, "1.pdf", PDF)
        .await
        .unwrap();
    let err = env
        .upload(&created.token, None, "2.pdf", PDF)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    assert_eq!(env.scan_jobs().await.len(), 1);
}

#[tokio::test]
async fn an_executable_named_like_a_pdf_is_415_and_stores_nothing() {
    let env = env().await;
    let created = env.create("bob", pdfs(None)).await;
    let mut exe = b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00\xff\xff\x00\x00".to_vec();
    exe.extend_from_slice(&[0u8; 64]);
    let cmd = RequestUploadCmd {
        secret: secret(&created.token),
        client_ip: None,
        name: "invoice.pdf".into(),
        uploader_name: Some("Ann".into()),
        declared_type: Some("application/pdf".into()),
        body: body(&exe),
        routed_to: None,
    };
    let err = upload_to_request(&env.world.services, None, cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnsupportedMediaType);
    assert_nothing_stored(&env).await;
}

#[tokio::test]
async fn an_anonymous_uploader_must_give_a_name() {
    let env = env().await;
    let created = env.create("bob", UploadLimits::default()).await;
    let cmd = RequestUploadCmd {
        secret: secret(&created.token),
        client_ip: None,
        name: "a.txt".into(),
        uploader_name: None,
        declared_type: None,
        body: body(b"hello"),
        routed_to: None,
    };
    let err = upload_to_request(&env.world.services, None, cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    assert_nothing_stored(&env).await;
}

#[tokio::test]
async fn a_burst_from_one_address_is_429_with_retry_after() {
    let env = env().await;
    let per_minute = env.world.services.settings.file_requests.uploads_per_minute;
    let created = env.create("bob", UploadLimits::default()).await;
    let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));
    for n in 0..per_minute {
        let name = format!("{n}.txt");
        env.upload_from(&created.token, None, &name, b"hi", ip)
            .await
            .unwrap();
    }
    let err = env
        .upload_from(&created.token, None, "late.txt", b"hi", ip)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::RateLimited);
    let wait = err.retry_after().unwrap();
    assert!(
        wait > Duration::ZERO && wait <= Duration::from_secs(60),
        "{wait:?}"
    );
    // Another address is not held back.
    let other = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 8));
    env.upload_from(&created.token, None, "other.txt", b"hi", other)
        .await
        .unwrap();
    env.world.clock.advance(wait);
    env.upload_from(&created.token, None, "later.txt", b"hi", ip)
        .await
        .unwrap();
}

#[tokio::test]
async fn ipv6_addresses_in_one_slash_64_share_a_per_client_budget() {
    let env = env().await;
    let per_minute = env.world.services.settings.file_requests.uploads_per_minute;
    let created = env.create("bob", UploadLimits::default()).await;
    let in_net = |host: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 7, 0, 0, 0, host));
    for n in 0..per_minute {
        let ip = in_net(u16::try_from(n).unwrap() + 1);
        env.upload_from(&created.token, None, &format!("{n}.txt"), b"hi", ip)
            .await
            .unwrap();
    }
    let err = env
        .upload_from(&created.token, None, "late.txt", b"hi", in_net(0xffff))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::RateLimited);
    // The next /64 is another client.
    let next = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 8, 0, 0, 0, 1));
    env.upload_from(&created.token, None, "other.txt", b"hi", next)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_burst_into_one_request_from_many_addresses_is_429() {
    let mut env = env().await;
    env.world
        .services
        .settings
        .file_requests
        .request_uploads_per_minute = 3;
    let created = env.create("bob", UploadLimits::default()).await;
    for n in 0..3u8 {
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, n));
        env.upload_from(&created.token, None, &format!("{n}.txt"), b"hi", ip)
            .await
            .unwrap();
    }
    let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9));
    let err = env
        .upload_from(&created.token, None, "x.txt", b"hi", ip)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::RateLimited);
    assert!(err.retry_after().is_some());
    let other = env.create("bob", UploadLimits::default()).await;
    env.upload_from(&other.token, None, "x.txt", b"hi", ip)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_eicar_upload_never_appears_and_a_clean_one_appears_with_an_event() {
    let env = env().await;
    let created = env.create("bob", UploadLimits::default()).await;
    let feed = changes::start_cursor(&env.world.services, &env.ctx("bob"))
        .await
        .unwrap();
    let clean = env
        .upload(&created.token, None, "clean.txt", b"hello")
        .await
        .unwrap();
    let infected = env
        .upload(&created.token, None, "eicar.txt", EICAR.as_bytes())
        .await
        .unwrap();
    env.scan_all().await;

    let folder = env
        .subfolder(&format!("Ann (unverified) {}", today(&env)))
        .await
        .unwrap();
    assert_eq!(env.listed(&folder).await, vec!["clean.txt"]);
    let state = env.world.uow.state().await;
    assert!(!state.tree.nodes.contains_key(&infected.node));
    drop(state);
    assert_eq!(
        env.world.uow.events_of(EventKind::FileInfected).await.len(),
        1
    );

    let cmd = ListChanges {
        after: feed.seq,
        drive: None,
        limit: 100,
        kinds: None,
    };
    let page = changes::list_changes(&env.world.services, &env.ctx("bob"), &cmd)
        .await
        .unwrap();
    let received: Vec<_> = page
        .events
        .iter()
        .filter(|e| e.kind == EventKind::FileRequestUploadReceived)
        .collect();
    assert_eq!(received.len(), 1, "only the clean file is announced");
    let event = received[0];
    assert_eq!(event.node, Some(clean.node));
    assert_eq!(event.payload["request"], created.request.id.to_string());
    assert_eq!(event.payload["uploader_name"], "Ann");
    assert_eq!(event.payload["uploader_verified"], false);
    assert!(
        page.events.iter().all(|e| e.node != Some(infected.node)),
        "the infected file never shows in the feed"
    );
}

fn one_file() -> UploadLimits {
    UploadLimits {
        max_files: Some(1),
        max_total_bytes: Some(100),
        ..UploadLimits::default()
    }
}

#[tokio::test]
async fn an_infected_upload_stops_counting_toward_the_limits() {
    let env = env().await;
    let created = env.create("bob", one_file()).await;
    env.upload(&created.token, None, "eicar.txt", EICAR.as_bytes())
        .await
        .unwrap();
    let err = env
        .upload(&created.token, None, "early.txt", b"hi")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge, "still pending");
    env.scan_all().await;
    env.upload(&created.token, None, "clean.txt", b"hi")
        .await
        .unwrap();
    let state = env.world.uow.state().await;
    let stored = &state.file_requests.requests[&(env.world.tenant(), created.request.id)];
    assert_eq!((stored.uploads, stored.bytes), (1, 2));
}

#[tokio::test]
async fn an_upload_the_sweep_deletes_stops_counting_toward_the_limits() {
    use crate::fakes::FakeSingletonLock;
    use crate::jobs::{SingletonRunner, Step};
    use crate::usecases::virus_scan::QuarantineSweep;

    let env = env().await;
    let created = env.create("bob", one_file()).await;
    env.upload(&created.token, None, "never-scanned.txt", b"hi")
        .await
        .unwrap();
    let max_age = Duration::from_hours(1);
    env.world.clock.advance(max_age * 2);
    let world = &env.world;
    let task = QuarantineSweep::new(world.uow.clone(), world.clock.clone(), max_age);
    let mut runner = SingletonRunner::new(Arc::new(FakeSingletonLock::default()), Arc::new(task));
    assert_eq!(runner.step().await.unwrap(), Step::Ran);
    env.upload(&created.token, None, "again.txt", b"hi")
        .await
        .unwrap();
}

#[tokio::test]
async fn an_undeliverable_parent_relationship_is_503_and_keeps_nothing() {
    let env = env().await;
    let created = env.create("bob", UploadLimits::default()).await;
    // The subfolder exists, so only the file's own relationship is at stake.
    env.upload(&created.token, None, "first.txt", b"one")
        .await
        .unwrap();
    env.world.rebac.set_unavailable(true);
    let err = env
        .upload(&created.token, None, "second.txt", b"two")
        .await
        .unwrap_err();
    env.world.rebac.set_unavailable(false);
    assert_eq!(err.code(), ErrorCode::Unavailable);

    let state = env.world.uow.state().await;
    let request = &state.file_requests.requests[&(env.world.tenant(), created.request.id)];
    assert_eq!(
        (request.uploads, request.bytes),
        (1, 3),
        "the totals are restored"
    );
    assert_eq!(state.file_requests.uploads.len(), 1);
    assert_eq!(
        state.tree.quarantined.len(),
        1,
        "only the first file is kept"
    );
    assert!(
        state
            .tree
            .nodes
            .values()
            .all(|n| n.name.as_str() != "second.txt")
    );
}

#[tokio::test]
async fn pre_commit_hooks_judge_anonymous_uploads_and_a_rejection_keeps_nothing() {
    let env = env().await;
    let created = env.create("bob", pdfs(None)).await;
    env.world
        .bind_hook("scanner", rustdrive_domain::HookTrigger::PreCommit)
        .await;
    env.world.hooks.reject_with("no reports today");

    let err = env
        .upload(&created.token, None, "report.pdf", PDF)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert!(env.listed(&env.inbox).await.is_empty(), "no subfolder");
    let runs = env.world.hooks.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].file.name, "report.pdf");
    assert_eq!(runs[0].file.mime, "application/pdf");
    let state = env.world.uow.state().await;
    assert!(state.versions.versions.is_empty());
    assert!(state.blobs.blobs.is_empty());
    drop(state);
    assert!(
        env.world.blobs.keys().is_empty(),
        "the stored object is removed"
    );
}

#[tokio::test]
async fn a_request_upload_runs_its_hook_before_any_transaction_or_event() {
    use crate::usecases::hooks::tests::{Observer, event_count};

    let mut env = env().await;
    let created = env.create("bob", pdfs(None)).await;
    env.world
        .bind_hook("observer", rustdrive_domain::HookTrigger::PreCommit)
        .await;
    let observer = Observer::new(&env.world);
    env.world.services.hooks = observer.clone();
    let before = event_count(&env.world).await;

    env.upload(&created.token, None, "report.pdf", PDF)
        .await
        .unwrap();

    assert_eq!(observer.events(), [before]);
    assert!(event_count(&env.world).await > before);
}

#[tokio::test]
async fn an_upload_counts_against_the_request_creator_and_a_full_tenant_refuses_without_figures() {
    use crate::quota::tests::support::{limit, user_bytes};
    let env = env().await;
    let created = env.create("bob", pdfs(None)).await;
    env.upload(&created.token, None, "a.pdf", PDF)
        .await
        .unwrap();
    let size = PDF.len() as u64;
    assert_eq!(
        user_bytes(&env.world, env.world.tenant(), "bob").await,
        (size, 0)
    );

    limit(&env.world, env.world.tenant(), size + 1).await;
    let before = env.world.uow.state().await;
    let err = env
        .upload(&created.token, None, "b.pdf", PDF)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    assert_eq!(
        err.quota_refusal(),
        None,
        "an anonymous uploader learns no figure"
    );
    assert!(!err.to_string().contains(&size.to_string()), "{err}");
    let after = env.world.uow.state().await;
    assert_eq!(
        after.versions.versions.len(),
        before.versions.versions.len()
    );
    let request = &after.file_requests.requests[&(env.world.tenant(), created.request.id)];
    assert_eq!(request.uploads, 1, "the refused file does not count");
}
