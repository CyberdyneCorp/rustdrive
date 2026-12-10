//! What a token opens, and when it stops working (tasks 6.2, 6.3).

use rustdrive_domain::UploadLimits;
use time::Duration;

use super::*;
use crate::error::ErrorCode;
use crate::ports::Clock;
use crate::usecases::tree::trash_node;

#[tokio::test]
async fn a_token_opens_its_request_and_an_unknown_one_is_404() {
    let env = env().await;
    let s = &env.world.services;
    let created = env.create("bob", pdfs(Some(10))).await;
    let opened = open_request(s, None, &secret(&created.token), None)
        .await
        .unwrap();
    assert_eq!(opened.title, "Receipts");
    assert_eq!(opened.limits.max_files, Some(10));
    let err = open_request(s, None, &[7; TOKEN_BYTES], None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn an_expired_request_is_gone() {
    let env = env().await;
    let s = &env.world.services;
    let cmd = NewFileRequest {
        folder: env.inbox.id,
        title: "Soon over".into(),
        instructions: None,
        limits: UploadLimits::default(),
        require_sign_in: false,
        expires_at: Some(env.world.clock.now() + Duration::hours(1)),
    };
    let created = create_request(s, &env.ctx("bob"), cmd).await.unwrap();
    env.upload(&created.token, None, "a.pdf", PDF)
        .await
        .unwrap();
    env.world
        .clock
        .advance(std::time::Duration::from_secs(3600));
    let err = open_request(s, None, &secret(&created.token), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LinkGone);
    let err = env
        .upload(&created.token, None, "b.pdf", PDF)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LinkGone);
}

#[tokio::test]
async fn a_request_that_requires_sign_in_refuses_anonymous_uploaders() {
    let env = env().await;
    let s = &env.world.services;
    let cmd = NewFileRequest {
        folder: env.inbox.id,
        title: "Staff only".into(),
        instructions: None,
        limits: UploadLimits::default(),
        require_sign_in: true,
        expires_at: None,
    };
    let created = create_request(s, &env.ctx("bob"), cmd).await.unwrap();
    let err = open_request(s, None, &secret(&created.token), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unauthenticated);
    let err = env
        .upload(&created.token, None, "a.pdf", PDF)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unauthenticated);
    assert!(env.scan_jobs().await.is_empty(), "nothing was stored");

    // Any signed-in user may upload, also one who cannot read the folder.
    let dave = env.ctx("dave");
    open_request(s, Some(&dave), &secret(&created.token), None)
        .await
        .unwrap();
    let receipt = env
        .upload(&created.token, Some(&dave), "a.pdf", PDF)
        .await
        .unwrap();
    assert_eq!(receipt.uploader_name, "dave");
}

#[tokio::test]
async fn a_request_whose_creator_lost_write_access_is_gone() {
    let env = env().await;
    let created = env.create("bob", UploadLimits::default()).await;
    env.world
        .authz
        .grant_drive("bob", env.drive.id, Access::Read);
    let err = env
        .upload(&created.token, None, "a.pdf", PDF)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LinkGone);
}

#[tokio::test]
async fn a_request_whose_folder_is_trashed_is_gone() {
    let env = env().await;
    let s = &env.world.services;
    let created = env.create("bob", UploadLimits::default()).await;
    trash_node(s, &env.ctx("alice"), env.inbox.id)
        .await
        .unwrap();
    let err = open_request(s, None, &secret(&created.token), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LinkGone);
}

#[tokio::test]
async fn an_unreachable_graph_answers_503_never_gone_or_open() {
    let env = env_with(TestAuthz::Rebac).await;
    let s = &env.world.services;
    let created = env.create("bob", UploadLimits::default()).await;
    env.world.graph.set_unavailable(true);
    let err = open_request(s, None, &secret(&created.token), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    let err = env
        .upload(&created.token, None, "a.pdf", PDF)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert!(env.scan_jobs().await.is_empty(), "nothing was stored");
}
