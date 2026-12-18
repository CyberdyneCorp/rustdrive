//! Thumbnails racing the end of their content on PostgreSQL (thumbnails task 3.4, TH8): a blob
//! shred, a tenant shred, and a delete followed by blob GC, each before the `thumbnail` job
//! decodes, between its decode and its commit, after its commit, and at the same time. In every
//! order no readable thumbnail remains, and no picture's object is left behind.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod holds_support;
mod moves_support;
mod usage_support;

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use rustdrive_application::content::gc::{BlobGc, GcDeps, GcMode, GcSettings, NoHolds};
use rustdrive_application::fakes::FakeThumbnailRenderer;
use rustdrive_application::jobs::Finished;
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget};
use rustdrive_application::usecases::tree::delete_node;
use rustdrive_application::{ErrorCode, Services};
use rustdrive_domain::{BlobId, Node, SubjectId, TenantId};
use uuid::Uuid;

use holds_support::{DecodeThen, Meanwhile, Stack, picture, stack};

/// How a source ends.
#[derive(Debug, Clone, Copy)]
enum End {
    BlobShred,
    TenantShred,
    DeleteAndCollect,
}

const ENDS: [End; 3] = [End::BlobShred, End::TenantShred, End::DeleteAndCollect];

/// What ends `file`, as a future that owns what it needs.
fn ending(s: &Stack, file: &Node, end: End) -> BoxFuture<'static, ()> {
    let (services, clock) = (s.services.clone(), s.clock.clone());
    let (tenant, alice) = (s.tenant(), s.alice.clone());
    let (node, version) = (file.id, file.current_version.unwrap());
    Box::pin(async move {
        match end {
            End::BlobShred => shred(&services, tenant, ShredTarget::Blob { version }).await,
            End::TenantShred => {
                let confirm = tenant;
                shred(&services, tenant, ShredTarget::Tenant { confirm }).await;
            }
            End::DeleteAndCollect => {
                delete_node(&services, &alice, node).await.unwrap();
                clock.advance(Duration::from_hours(24 * 30));
                BlobGc::new(gc(&services)).run_once().await.unwrap();
            }
        }
    })
}

async fn shred(services: &Services, tenant: TenantId, target: ShredTarget) {
    let manager = KeyManager::from_services(services);
    manager
        .shred(tenant, &SubjectId::new("keys"), target)
        .await
        .unwrap();
}

/// Blob GC enforcing, with no other holds.
fn gc(services: &Services) -> GcDeps {
    GcDeps {
        uow: services.uow.clone(),
        store: services.blobs.clone(),
        clock: services.clock.clone(),
        holds: Arc::new(NoHolds),
        settings: GcSettings {
            mode: GcMode::Enforce,
            ..GcSettings::default()
        },
    }
}

/// A photo of alice's, with its content.
async fn photo(s: &Stack, name: &str) -> (Node, BlobId) {
    let file = s
        .upload(s.root, name, b"a photo, as far as the fake decoder cares")
        .await;
    let file = file.unwrap();
    let source = s.blobs_of(file.id).await[0];
    (file, source)
}

/// No blob that no version uses (a picture) is readable, and every stored object is named by a
/// row: nothing of a thumbnail is left to read.
async fn assert_nothing_readable(s: &Stack, what: &str) {
    let sql = "SELECT b.id FROM blobs b
               WHERE NOT EXISTS (SELECT 1 FROM versions v
                                 WHERE v.tenant_id = b.tenant_id AND v.blob_id = b.id)";
    let pictures: Vec<Uuid> = sqlx::query_scalar(sql)
        .fetch_all(s.db.pool())
        .await
        .unwrap();
    for picture in pictures {
        let readable = s.readable(BlobId::from_uuid(picture)).await;
        assert!(!readable, "{what}: picture {picture} is readable");
    }
    let named: Vec<String> = sqlx::query_scalar("SELECT object_key FROM blobs")
        .fetch_all(s.db.pool())
        .await
        .unwrap();
    for key in s.store.keys() {
        assert!(named.contains(&key), "{what}: {key} is named by no row");
    }
}

#[tokio::test]
async fn an_end_before_the_decode_leaves_nothing_to_make() {
    for end in ENDS {
        let Some(s) = stack().await else { return };
        let (file, source) = photo(&s, "photo.png").await;
        ending(&s, &file, end).await;
        let renderer = Arc::new(FakeThumbnailRenderer::default());
        renderer.script(Ok(picture()));
        let finished = s.run_thumbnail(source, renderer.clone()).await;
        assert_eq!(finished, Finished::Succeeded, "{end:?}");
        assert_eq!(renderer.decodes(), 0, "{end:?}: nothing decoded");
        assert_eq!(s.thumbnails().await, 0, "{end:?}");
        assert_nothing_readable(&s, &format!("{end:?} before")).await;
    }
}

#[tokio::test]
async fn an_end_between_the_decode_and_the_commit_stores_nothing() {
    for end in ENDS {
        let Some(s) = stack().await else { return };
        let (file, source) = photo(&s, "photo.png").await;
        let meanwhile: Meanwhile = {
            let future = std::sync::Mutex::new(Some(ending(&s, &file, end)));
            Box::new(move || future.lock().unwrap().take().expect("runs once"))
        };
        let finished = s
            .run_thumbnail(source, Arc::new(DecodeThen { meanwhile }))
            .await;
        assert_eq!(finished, Finished::Succeeded, "{end:?}");
        assert_eq!(
            s.picture_of(source).await,
            None,
            "{end:?}: nothing recorded"
        );
        assert_nothing_readable(&s, &format!("{end:?} between")).await;
    }
}

#[tokio::test]
async fn an_end_after_the_commit_makes_the_picture_unreadable() {
    for end in ENDS {
        let Some(s) = stack().await else { return };
        let (file, source) = photo(&s, "photo.png").await;
        let picture = s.make_thumbnail(source).await;
        assert!(s.readable(picture).await);
        ending(&s, &file, end).await;
        assert!(!s.readable(picture).await, "{end:?}");
        assert_nothing_readable(&s, &format!("{end:?} after")).await;
    }
}

/// The job and the end run at the same time, many times over: whichever commits first, the
/// other sees it (the job's commit locks the source's row and the KEK's).
#[tokio::test]
async fn an_end_at_the_same_time_leaves_nothing_readable() {
    for end in [End::BlobShred, End::TenantShred] {
        let Some(s) = stack().await else { return };
        let s = Arc::new(s);
        for round in 0..8 {
            let (file, source) = photo(&s, &format!("photo-{round}.png")).await;
            let job = {
                let s = s.clone();
                tokio::spawn(async move {
                    let renderer = Arc::new(FakeThumbnailRenderer::default());
                    renderer.script(Ok(picture()));
                    s.run_thumbnail(source, renderer).await
                })
            };
            ending(&s, &file, end).await;
            let finished = job.await.unwrap();
            assert!(
                matches!(finished, Finished::Succeeded | Finished::Retrying(_)),
                "{end:?} round {round}: {finished:?}"
            );
            assert_nothing_readable(&s, &format!("{end:?} round {round}")).await;
        }
    }
}

/// A request for the shredded file answers 410, whichever came first.
#[tokio::test]
async fn a_request_after_a_shred_answers_content_destroyed() {
    use rustdrive_application::usecases::thumbnails::request_thumbnail;

    let Some(mut s) = stack().await else { return };
    s.services.settings.thumbnails.decoder = Some(1);
    let (file, source) = photo(&s, "photo.png").await;
    s.make_thumbnail(source).await;
    ending(&s, &file, End::BlobShred).await;
    let err = request_thumbnail(&s.services, &s.alice, file.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ContentDestroyed);
}
