//! Creating, listing, changing, closing and deleting requests (task 6.1).

use rustdrive_domain::{EventKind, FileRequestId, UploadLimits};
use time::Duration;
use uuid::Uuid;

use super::super::token;
use super::*;
use crate::error::ErrorCode;
use crate::ports::Clock;

#[tokio::test]
async fn creating_returns_the_token_once_and_stores_only_its_hash() {
    let env = env().await;
    let created = env.create("bob", pdfs(Some(10))).await;
    assert_eq!(created.url, format!("/r/{}", created.token));
    assert_eq!(created.request.folder, env.inbox.id);
    assert_eq!(created.request.drive, env.drive.id);
    assert_eq!(created.request.created_by.as_str(), "bob");

    let state = env.world.uow.state().await;
    let stored = &state.file_requests.requests[&(env.world.tenant(), created.request.id)];
    assert_eq!(stored.token_hash, token::hash(&secret(&created.token)));
    assert!(!format!("{stored:?}").contains(&created.token));
    let printed = format!("{created:?}");
    assert!(!printed.contains(&created.token), "{printed}");
    assert!(printed.contains("/r/<redacted>"), "{printed}");
    let events = env.world.uow.events_of(EventKind::FileRequestCreated).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].node, Some(env.inbox.id));
    assert_eq!(events[0].payload["request"], created.request.id.to_string());
    assert!(
        !events[0]
            .payload
            .values()
            .any(|v| v.to_string().contains(&created.token))
    );
}

#[tokio::test]
async fn the_url_uses_the_public_base_url() {
    let mut env = env().await;
    env.world.services.settings.file_requests.public_base_url =
        Some("https://drive.example/".into());
    let created = env.create("bob", UploadLimits::default()).await;
    assert_eq!(
        created.url,
        format!("https://drive.example/r/{}", created.token)
    );
}

fn new_request(folder: rustdrive_domain::NodeId) -> NewFileRequest {
    NewFileRequest {
        folder,
        title: "Receipts".into(),
        instructions: None,
        limits: UploadLimits::default(),
        require_sign_in: false,
        expires_at: None,
    }
}

#[tokio::test]
async fn a_viewer_gets_403_and_an_outsider_404() {
    let env = env().await;
    let s = &env.world.services;
    let err = create_request(s, &env.ctx("carol"), new_request(env.inbox.id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = create_request(s, &env.ctx("mallory"), new_request(env.inbox.id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert!(
        env.world
            .uow
            .state()
            .await
            .file_requests
            .requests
            .is_empty()
    );
}

#[tokio::test]
async fn invalid_settings_are_refused() {
    let env = env().await;
    let s = &env.world.services;
    let now = env.world.clock.now();
    let cap = s.settings.file_requests.max_file_bytes;
    let cases: Vec<(&str, NewFileRequest)> = vec![
        (
            "empty title",
            NewFileRequest {
                title: "  ".into(),
                ..new_request(env.inbox.id)
            },
        ),
        (
            "zero files",
            NewFileRequest {
                limits: UploadLimits {
                    max_files: Some(0),
                    ..UploadLimits::default()
                },
                ..new_request(env.inbox.id)
            },
        ),
        (
            "above the cap",
            NewFileRequest {
                limits: UploadLimits {
                    max_file_bytes: Some(cap + 1),
                    ..UploadLimits::default()
                },
                ..new_request(env.inbox.id)
            },
        ),
        (
            "bad type",
            NewFileRequest {
                limits: UploadLimits {
                    allowed_mime_types: vec!["pdf".into()],
                    ..UploadLimits::default()
                },
                ..new_request(env.inbox.id)
            },
        ),
        (
            "past expiry",
            NewFileRequest {
                expires_at: Some(now - Duration::seconds(1)),
                ..new_request(env.inbox.id)
            },
        ),
        (
            "long instructions",
            NewFileRequest {
                instructions: Some("x".repeat(4001)),
                ..new_request(env.inbox.id)
            },
        ),
    ];
    for (label, cmd) in cases {
        let err = create_request(s, &env.ctx("bob"), cmd).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{label}");
    }
}

#[tokio::test]
async fn a_request_needs_a_live_folder() {
    let env = env().await;
    let s = &env.world.services;
    let file = env.create("alice", UploadLimits::default()).await;
    env.upload(&file.token, None, "a.pdf", PDF).await.unwrap();
    env.scan_all().await;
    let state = env.world.uow.state().await;
    let file = state
        .tree
        .nodes
        .values()
        .find(|n| n.name.as_str() == "a.pdf");
    let file = file.cloned().unwrap();
    let err = create_request(s, &env.ctx("alice"), new_request(file.id))
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::InvalidRequest,
        "a file is not a folder"
    );
}

#[tokio::test]
async fn managers_list_every_request_and_writers_their_own() {
    let env = env().await;
    let s = &env.world.services;
    let mine = env.create("bob", UploadLimits::default()).await.request.id;
    let theirs = env
        .create("alice", UploadLimits::default())
        .await
        .request
        .id;
    let ids = async |who: &str| {
        list_requests(s, &env.ctx(who), env.inbox.id, &PageRequest::first(10))
            .await
            .map(|p| p.items.into_iter().map(|r| r.id).collect::<Vec<_>>())
    };
    assert_eq!(ids("alice").await.unwrap(), vec![theirs, mine]);
    assert_eq!(ids("bob").await.unwrap(), vec![mine]);
    assert_eq!(ids("carol").await.unwrap_err().code(), ErrorCode::Forbidden);
    assert_eq!(
        ids("mallory").await.unwrap_err().code(),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn the_creator_and_managers_change_a_request_others_get_403_or_404() {
    let env = env().await;
    let s = &env.world.services;
    let id = env.create("bob", pdfs(Some(10))).await.request.id;
    let rename = RequestChanges {
        title: Some("Invoices".into()),
        max_files: Some(3),
        ..RequestChanges::default()
    };
    let changed = update_request(s, &env.ctx("bob"), id, rename.clone())
        .await
        .unwrap();
    assert_eq!(changed.title, "Invoices");
    assert_eq!(changed.limits.max_files, Some(3));
    assert_eq!(changed.limits.allowed_mime_types, vec!["application/pdf"]);
    update_request(s, &env.ctx("alice"), id, rename.clone())
        .await
        .unwrap();
    let err = update_request(s, &env.ctx("carol"), id, rename.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = update_request(s, &env.ctx("mallory"), id, rename.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let unknown = FileRequestId::from_uuid(Uuid::now_v7());
    let err = update_request(s, &env.ctx("alice"), unknown, rename)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let updated = env.world.uow.events_of(EventKind::FileRequestUpdated).await;
    assert_eq!(updated.len(), 1, "the second change changed nothing");
    assert!(updated[0].audited, "every change to a request is audited");
}

#[tokio::test]
async fn another_writer_cannot_manage_someone_elses_request() {
    let env = env().await;
    let s = &env.world.services;
    let id = env
        .create("alice", UploadLimits::default())
        .await
        .request
        .id;
    let err = delete_request(s, &env.ctx("bob"), id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn closing_keeps_the_files_and_cannot_be_undone() {
    let env = env().await;
    let s = &env.world.services;
    let created = env.create("bob", UploadLimits::default()).await;
    env.upload(&created.token, None, "a.pdf", PDF)
        .await
        .unwrap();
    let close = RequestChanges {
        closed: Some(true),
        ..RequestChanges::default()
    };
    let closed = update_request(s, &env.ctx("bob"), created.request.id, close)
        .await
        .unwrap();
    assert!(closed.closed_at.is_some());
    assert_eq!(
        env.world
            .uow
            .events_of(EventKind::FileRequestClosed)
            .await
            .len(),
        1
    );
    let reopen = RequestChanges {
        closed: Some(false),
        ..RequestChanges::default()
    };
    let err = update_request(s, &env.ctx("bob"), created.request.id, reopen)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    let err = env
        .upload(&created.token, None, "b.pdf", PDF)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LinkGone);
    env.scan_all().await;
    let folder = env
        .subfolder(&format!(
            "Ann (unverified) {}",
            env.world.clock.now().date()
        ))
        .await
        .unwrap();
    assert_eq!(env.listed(&folder).await, vec!["a.pdf"]);
}

#[tokio::test]
async fn deleting_keeps_the_files_and_the_token_stops_working() {
    let env = env().await;
    let s = &env.world.services;
    let created = env.create("bob", UploadLimits::default()).await;
    env.upload(&created.token, None, "a.pdf", PDF)
        .await
        .unwrap();
    delete_request(s, &env.ctx("bob"), created.request.id)
        .await
        .unwrap();
    let deleted = env.world.uow.events_of(EventKind::FileRequestDeleted).await;
    assert_eq!(deleted.len(), 1);
    assert!(deleted[0].audited);
    let err = open_request(s, None, &secret(&created.token), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    env.scan_all().await;
    let folder = env
        .subfolder(&format!(
            "Ann (unverified) {}",
            env.world.clock.now().date()
        ))
        .await
        .unwrap();
    assert_eq!(env.listed(&folder).await, vec!["a.pdf"]);
}
