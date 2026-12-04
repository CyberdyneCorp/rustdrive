//! Phase-2 wire behavior against a scripted server: what the sharing, link, file-request and
//! group calls send, how the public token calls keep the caller's credentials to themselves, and
//! the typed errors of the public routes (`link_gone`, `password_required`, `rate_limited` with
//! `Retry-After`).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod scripted;

use std::time::Duration;

use axum::http::Method;
use rustdrive_client::types::file_requests::RequestUploadQuery;
use rustdrive_client::types::links::{
    CreateLinkRequest, LinkRole, PublicContentQuery, PublicShareQuery,
};
use rustdrive_client::types::sharing::{CreatePermissionRequest, ShareRole, Subject, SubjectType};
use rustdrive_client::types::{ErrorCode, PageQuery};
use rustdrive_client::{Client, Error, collect_all};
use serde_json::json;
use uuid::Uuid;

use crate::scripted::{answer, json_answer, scripted, serve};

const TOKEN: &str = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio";
const AT: &str = "2026-12-04T10:00:00Z";

fn problem(status: u16, code: &str, headers: &[(&str, &str)]) -> axum::response::Response {
    let mut all = vec![("content-type", "application/problem+json")];
    all.extend_from_slice(headers);
    let body = json!({"type": "about:blank", "title": "t", "status": status, "code": code});
    answer(status, &all, body.to_string())
}

fn public_share_json() -> serde_json::Value {
    let node = json!({
        "id": Uuid::from_u128(1), "name": "Q4", "kind": "folder", "mimeType": null, "size": 0,
        "modifiedAt": AT
    });
    json!({"role": "view", "rootId": Uuid::from_u128(1), "node": node, "children": []})
}

fn permission_json(n: u128) -> serde_json::Value {
    json!({
        "id": Uuid::from_u128(n), "subject": {"type": "group", "id": "g1"}, "role": "editor",
        "grantedBy": "alice", "grantedAt": AT
    })
}

#[tokio::test]
async fn share_link_calls_send_the_password_but_never_the_callers_credentials() {
    let (script, client) = scripted().await;
    let client = client.with_tenant("org-b");
    script.answer(json_answer(200, &public_share_json()));
    let query = PublicShareQuery {
        node_id: Some(Uuid::from_u128(2)),
        page_size: Some(10),
        page_token: None,
    };

    let share = client
        .open_link(TOKEN, Some("hunter2"), &query)
        .await
        .unwrap();

    assert_eq!(share.role, LinkRole::View);
    let seen = &script.seen()[0];
    assert_eq!(seen.method, Method::GET);
    assert_eq!(
        seen.uri,
        format!("/v1/s/{TOKEN}?nodeId={}&pageSize=10", Uuid::from_u128(2))
    );
    assert_eq!(seen.header("rustdrive-link-password"), Some("hunter2"));
    assert_eq!(seen.header("authorization"), None);
    assert_eq!(seen.header("x-rustdrive-tenant"), None);
}

#[tokio::test]
async fn link_content_is_streamed_without_credentials() {
    let (script, client) = scripted().await;
    script.answer(answer(
        200,
        &[("content-type", "application/octet-stream")],
        "hello",
    ));

    let stream = client
        .download_link_content(TOKEN, None, &PublicContentQuery::default())
        .await
        .unwrap();

    assert_eq!(stream.bytes().await.unwrap().as_ref(), b"hello");
    let seen = &script.seen()[0];
    assert_eq!(seen.uri, format!("/v1/s/{TOKEN}/content"));
    assert_eq!(seen.header("authorization"), None);
    assert_eq!(seen.header("rustdrive-link-password"), None);
}

#[tokio::test]
async fn file_request_calls_send_the_bearer_token_only_when_the_client_has_one() {
    let (script, base) = serve().await;
    let request = json!({
        "title": "Receipts", "instructions": null, "maxFileBytes": null, "maxFiles": null,
        "maxTotalBytes": null, "allowedMimeTypes": [], "requireSignIn": true, "expiresAt": null
    });
    script.answer(json_answer(200, &request));
    script.answer(json_answer(200, &request));
    let signed_in = Client::new(&base)
        .unwrap()
        .with_token("tok")
        .with_tenant("org-b");

    let opened = signed_in.open_file_request(TOKEN).await.unwrap();
    Client::new(&base)
        .unwrap()
        .open_file_request(TOKEN)
        .await
        .unwrap();

    assert!(opened.require_sign_in);
    let seen = script.seen();
    assert_eq!(seen[0].uri, format!("/v1/r/{TOKEN}"));
    assert_eq!(seen[0].header("authorization"), Some("Bearer tok"));
    assert_eq!(seen[0].header("x-rustdrive-tenant"), None);
    assert_eq!(seen[1].header("authorization"), None);
}

#[tokio::test]
async fn file_request_upload_streams_the_bytes_with_its_name() {
    let (script, base) = serve().await;
    let receipt = json!({"id": Uuid::from_u128(3), "size": 5, "receivedAt": AT});
    script.answer(json_answer(201, &receipt));
    let query = RequestUploadQuery {
        name: "a b.txt".into(),
        uploader_name: Some("Dana".into()),
    };

    let got = Client::new(&base)
        .unwrap()
        .upload_to_file_request(TOKEN, &query, "hello")
        .await
        .unwrap();

    assert_eq!((got.id, got.size), (Uuid::from_u128(3), 5));
    let seen = &script.seen()[0];
    assert_eq!(seen.method, Method::POST);
    assert_eq!(
        seen.uri,
        format!("/v1/r/{TOKEN}/uploads?name=a+b.txt&uploaderName=Dana")
    );
    assert_eq!(
        seen.header("content-type"),
        Some("application/octet-stream")
    );
    assert_eq!(seen.body.as_ref(), b"hello");
}

#[tokio::test]
async fn public_failures_are_typed_errors() {
    let (script, client) = scripted().await;
    script
        .answer(problem(410, "link_gone", &[]))
        .answer(problem(401, "password_required", &[]))
        .answer(problem(429, "rate_limited", &[("retry-after", "30")]));
    let query = PublicShareQuery::default();

    let gone = client.open_link(TOKEN, None, &query).await.unwrap_err();
    let locked = client.open_link(TOKEN, None, &query).await.unwrap_err();
    let limited = client
        .open_link(TOKEN, Some("wrong"), &query)
        .await
        .unwrap_err();

    assert_eq!(
        (gone.status(), gone.code()),
        (Some(410), Some(ErrorCode::LinkGone))
    );
    assert_eq!(locked.code(), Some(ErrorCode::PasswordRequired));
    assert_eq!(limited.code(), Some(ErrorCode::RateLimited));
    assert_eq!(limited.retry_after(), Some(Duration::from_secs(30)));
}

#[tokio::test]
async fn a_failed_public_call_does_not_reveal_the_token() {
    // Bind and drop a listener, so the port refuses connections.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let client = Client::new(&base).unwrap();

    let link = client
        .open_link(TOKEN, None, &PublicShareQuery::default())
        .await
        .unwrap_err();
    let request = client.open_file_request(TOKEN).await.unwrap_err();

    for err in [link, request] {
        assert!(matches!(err, Error::Transport(_)), "{err:?}");
        assert!(!format!("{err} {err:?}").contains(TOKEN), "{err:?}");
    }
}

#[tokio::test]
async fn grants_send_typed_subjects_and_pages_follow_tokens() {
    let (script, client) = scripted().await;
    let file = Uuid::from_u128(1);
    script
        .answer(json_answer(201, &permission_json(5)))
        .answer(json_answer(
            200,
            &json!({"permissions": [permission_json(5)], "nextPageToken": "p2"}),
        ))
        .answer(json_answer(
            200,
            &json!({"permissions": [permission_json(6)]}),
        ));
    let grant = CreatePermissionRequest {
        subject: Subject {
            kind: SubjectType::Group,
            id: "g1".into(),
        },
        role: ShareRole::Editor,
    };

    let created = client.create_permission(file, &grant).await.unwrap();
    let all = collect_all(|page_token| {
        let query = PageQuery {
            page_size: None,
            page_token,
        };
        let client = &client;
        async move { client.list_permissions(file, &query).await }
    })
    .await
    .unwrap();

    assert_eq!(created.subject.kind, SubjectType::Group);
    assert_eq!(all.len(), 2);
    let seen = script.seen();
    assert_eq!(seen[0].uri, format!("/v1/files/{file}/permissions"));
    let body: serde_json::Value = serde_json::from_slice(&seen[0].body).unwrap();
    assert_eq!(
        body,
        json!({"subject": {"type": "group", "id": "g1"}, "role": "editor"})
    );
    assert!(seen[2].uri.ends_with("permissions?pageToken=p2"));
}

#[tokio::test]
async fn created_link_returns_its_token_once() {
    let (script, client) = scripted().await;
    let link = json!({
        "id": Uuid::from_u128(7), "fileId": Uuid::from_u128(1), "role": "edit", "expiresAt": null,
        "hasPassword": true, "maxDownloads": 3, "downloads": 0, "createdBy": "alice",
        "createdAt": AT, "revokedAt": null
    });
    script.answer(json_answer(
        201,
        &json!({"link": link, "url": format!("/s/{TOKEN}"), "token": TOKEN}),
    ));
    let request = CreateLinkRequest {
        role: LinkRole::Edit,
        expires_at: None,
        password: Some("hunter2".into()),
        max_downloads: Some(3),
    };

    let created = client
        .create_link(Uuid::from_u128(1), &request)
        .await
        .unwrap();

    assert_eq!(created.token, TOKEN);
    assert!(created.link.has_password);
    let body: serde_json::Value = serde_json::from_slice(&script.seen()[0].body).unwrap();
    assert_eq!(
        body,
        json!({"role": "edit", "password": "hunter2", "maxDownloads": 3})
    );
}

#[tokio::test]
async fn group_members_are_percent_encoded_in_the_path() {
    let (script, client) = scripted().await;
    script.answer(json_answer(
        200,
        &json!({"subject": "user/1", "addedBy": "root", "addedAt": AT}),
    ));
    let group = Uuid::from_u128(4);

    client.put_group_member(group, "user/1").await.unwrap();

    let seen = &script.seen()[0];
    assert_eq!(seen.method, Method::PUT);
    assert_eq!(
        seen.uri,
        format!("/v1/admin/groups/{group}/members/user%2F1")
    );
}
