//! The contract every [`ThumbnailRepo`](crate::ports::ThumbnailRepo) passes (thumbnails task
//! 2.4).
//!
//! One list of cases, expanded by [`thumbnail_contract_tests!`](crate::thumbnail_contract_tests)
//! into one test per case, runs on the fakes (this crate's tests) and on `PostgreSQL`
//! (`crates/adapters/postgres/tests/thumbnails.rs`). Each case gets a fresh database with the
//! two tenants of [`World`], seeded through the ports.

use std::sync::Arc;

use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, KekState, KekVersion, OrgId, Tenant, TenantId, TenantKek,
    Thumbnail, ThumbnailOutcome, ThumbnailReason, ThumbnailSize, Timestamp,
};
use time::macros::datetime;
use uuid::Uuid;

use crate::AppError;
use crate::uow::{Tx, UnitOfWork};

const AT: Timestamp = datetime!(2026-12-18 12:00 UTC);

/// Expands into one `#[tokio::test]` per contract case. `$database` is a future of
/// `Option<(Arc<dyn UnitOfWork>, guard)>` on an empty database, with whatever keeps it alive;
/// `None` skips (no database configured).
#[macro_export]
macro_rules! thumbnail_contract_tests {
    ($database:expr) => {
        $crate::thumbnail_contract_tests!(@cases $database;
            nothing_is_known_at_first,
            a_picture_is_recorded_as_it_was_made,
            refusals_and_failures_keep_their_reason,
            a_retry_replaces_a_refusal_or_a_failure,
            a_ready_thumbnail_is_never_replaced,
            each_size_has_its_own_record,
            dropping_a_source_returns_every_size_and_leaves_the_others,
            sources_are_listed_in_id_order_by_pages,
            another_tenant_sees_and_drops_nothing,
            both_blobs_must_be_the_tenants,
            a_picture_belongs_to_one_thumbnail,
            a_blob_with_a_record_cannot_be_collected,
            a_source_may_have_a_thumbnail_while_active_and_referenced,
            a_source_under_a_destroyed_kek_may_have_no_thumbnail);
    };
    (@cases $database:expr; $($case:ident),+) => {
        $(
            #[tokio::test]
            async fn $case() {
                let Some((uow, _guard)) = $database.await else { return };
                let world = $crate::thumbnails::contract::World::seed(uow).await;
                $crate::thumbnails::contract::cases::$case(&world).await;
            }
        )+
    };
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

/// Blob `n`.
pub fn blob(n: u128) -> BlobId {
    BlobId::from_uuid(id(n))
}

/// Tenant A holds sources 1 to 8 and pictures 0x101 to 0x108; tenant B source 0x201 and picture
/// 0x301. Every blob is active and unreferenced.
#[derive(Debug)]
pub struct World {
    pub uow: Arc<dyn UnitOfWork>,
    pub a: TenantId,
    pub b: TenantId,
}

impl World {
    /// Seeds both tenants on an empty database.
    pub async fn seed(uow: Arc<dyn UnitOfWork>) -> Self {
        let (a, b) = (TenantId::from_uuid(id(0x7A)), TenantId::from_uuid(id(0x7B)));
        let mut tx = uow.begin().await.expect("begin");
        let seed = tx.as_mut();
        insert_tenant(seed, a, "t7a").await;
        insert_tenant(seed, b, "t7b").await;
        for n in (1..=8).chain(0x101..=0x108) {
            insert_blob(seed, a, n).await;
        }
        for n in [0x201, 0x301] {
            insert_blob(seed, b, n).await;
        }
        tx.commit().await.expect("commit the seed");
        Self { uow, a, b }
    }

    async fn begin(&self) -> Box<dyn Tx> {
        self.uow.begin().await.expect("begin")
    }

    /// Records `thumbnail` in a transaction of its own.
    pub async fn record(&self, thumbnail: &Thumbnail) -> Result<bool, AppError> {
        let mut tx = self.begin().await;
        let recorded = tx.thumbnails().record(thumbnail).await?;
        tx.commit().await?;
        Ok(recorded)
    }

    /// Records each of `thumbnails`, all of which are new.
    pub async fn record_all(&self, thumbnails: &[Thumbnail]) {
        for thumbnail in thumbnails {
            let recorded = self.record(thumbnail).await;
            assert!(recorded.expect("record"), "{thumbnail:?}");
        }
    }

    /// Claims blob `n` of tenant A for collection and deletes its row, in a transaction of its
    /// own: blob GC's last step.
    pub async fn collect(&self, n: u128) -> Result<bool, AppError> {
        let mut tx = self.begin().await;
        let claimed = tx.blobs().claim_for_collection(self.a, &[blob(n)]).await?;
        assert_eq!(claimed, [blob(n)], "{n:#x} is unreferenced");
        let finished = tx.blobs().finish_collection(self.a, blob(n)).await?;
        tx.commit().await?;
        Ok(finished)
    }

    pub async fn find(
        &self,
        tenant: TenantId,
        source: u128,
        size: ThumbnailSize,
    ) -> Option<Thumbnail> {
        let mut tx = self.begin().await;
        let found = tx.thumbnails().find(tenant, blob(source), size).await;
        found.expect("find")
    }

    /// Drops the records of `sources` and commits.
    pub async fn drop_sources(&self, tenant: TenantId, sources: &[u128]) -> Vec<Thumbnail> {
        let ids: Vec<BlobId> = sources.iter().copied().map(blob).collect();
        let mut tx = self.begin().await;
        let mut dropped = tx.thumbnails().drop_by_source(tenant, &ids).await;
        let dropped = dropped.as_mut().expect("drop_by_source");
        tx.commit().await.expect("commit");
        dropped.sort_by_key(|t| (t.source, t.size));
        dropped.clone()
    }

    /// Whether a thumbnail of `source` of `tenant` under KEK `kek` may be stored, asked in a
    /// transaction of its own.
    pub async fn may_store(&self, tenant: TenantId, source: u128, kek: KekVersion) -> bool {
        let mut tx = self.begin().await;
        let locked = tx.thumbnails().lock_source(tenant, blob(source), kek).await;
        locked.expect("lock_source")
    }

    /// Runs `change` on a transaction of its own and commits.
    pub async fn change<F>(&self, change: F)
    where
        F: for<'t> FnOnce(
            &'t mut dyn Tx,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), AppError>> + Send + 't>,
        >,
    {
        let mut tx = self.begin().await;
        change(tx.as_mut()).await.expect("change");
        tx.commit().await.expect("commit");
    }

    /// Every source of `tenant` with a record, read in pages of `limit`.
    pub async fn sources(&self, tenant: TenantId, limit: u16) -> Vec<BlobId> {
        let mut tx = self.begin().await;
        let (mut all, mut after) = (Vec::new(), None);
        loop {
            let page = tx.thumbnails().sources(tenant, after, limit).await;
            let page = page.expect("sources");
            assert!(page.len() <= usize::from(limit));
            let Some(last) = page.last().copied() else {
                return all;
            };
            all.extend(page);
            after = Some(last);
        }
    }
}

/// The ready record of `source` of tenant A, showing `picture`.
pub fn ready(source: u128, picture: u128) -> Thumbnail {
    let outcome = ThumbnailOutcome::Ready {
        blob: blob(picture),
        width: 512,
        height: 384,
    };
    record_of(TenantId::from_uuid(id(0x7A)), source, outcome)
}

/// The record of a decode of `source` of tenant A that ended with `reason`.
pub fn without_picture(source: u128, reason: ThumbnailReason) -> Thumbnail {
    let outcome = ThumbnailOutcome::without_picture(reason, AT);
    record_of(TenantId::from_uuid(id(0x7A)), source, outcome)
}

fn record_of(tenant: TenantId, source: u128, outcome: ThumbnailOutcome) -> Thumbnail {
    Thumbnail {
        tenant,
        source: blob(source),
        size: ThumbnailSize::DEFAULT,
        outcome,
        decoder_version: 1,
        created_at: AT,
    }
}

async fn insert_tenant(tx: &mut dyn Tx, tenant: TenantId, short: &str) {
    let row = Tenant {
        id: tenant,
        org: OrgId::new(format!("org-{short}")),
        name: "Org".into(),
        short_id: short.into(),
        cipher: Cipher::default(),
        kms_key_id: "master".into(),
        convergence_secret_wrapped: vec![1],
        locator_secret_wrapped: vec![2],
        object_secret_wrapped: vec![3],
        quota_bytes: None,
        created_at: AT,
    };
    let stored = tx.tenants().insert_if_absent(&row).await;
    assert_eq!(stored.expect("insert the tenant").id, tenant);
    let kek = TenantKek {
        tenant,
        version: KekVersion::FIRST,
        wrapped: Some(vec![1]),
        kms_key_id: "master".into(),
        state: KekState::Active,
        created_at: AT,
    };
    tx.tenants().insert_kek(&kek).await.expect("insert the KEK");
}

async fn insert_blob(tx: &mut dyn Tx, tenant: TenantId, n: u128) {
    let row = Blob {
        id: blob(n),
        tenant,
        locator: None,
        object_key: format!("t/{tenant}/{n}"),
        size: 1,
        refcount: 0,
        wrapped_dek: Some(vec![1]),
        kek_version: KekVersion::FIRST,
        cipher: Cipher::default(),
        segment_size: 65_536,
        confidential: false,
        state: BlobState::Active,
        created_at: AT,
    };
    let stored = tx.blobs().insert_or_get(&row).await;
    assert_eq!(stored.expect("insert the blob").id, row.id);
}

/// The cases, in the order of [`thumbnail_contract_tests!`](crate::thumbnail_contract_tests).
pub mod cases {
    use rustdrive_domain::{KekState, KekVersion, ThumbnailReason, ThumbnailSize};

    use super::{World, blob, ready, without_picture};

    const SIZE: ThumbnailSize = ThumbnailSize::DEFAULT;

    pub async fn nothing_is_known_at_first(w: &World) {
        assert_eq!(w.find(w.a, 1, SIZE).await, None);
        assert_eq!(w.sources(w.a, 10).await, []);
        assert_eq!(w.drop_sources(w.a, &[1, 2]).await, []);
    }

    pub async fn a_picture_is_recorded_as_it_was_made(w: &World) {
        let made = ready(1, 0x101);
        assert!(w.record(&made).await.expect("record"));
        assert_eq!(w.find(w.a, 1, SIZE).await, Some(made));
        assert_eq!(w.find(w.a, 2, SIZE).await, None, "another source");
    }

    pub async fn refusals_and_failures_keep_their_reason(w: &World) {
        for (source, reason) in (1..).zip(ThumbnailReason::ALL.iter().copied()) {
            let recorded = without_picture(source, reason);
            assert!(w.record(&recorded).await.expect("record"), "{reason}");
            assert_eq!(w.find(w.a, source, SIZE).await, Some(recorded), "{reason}");
            assert_eq!(recorded.outcome.reason(), Some(reason));
        }
    }

    pub async fn a_retry_replaces_a_refusal_or_a_failure(w: &World) {
        let failed = without_picture(1, ThumbnailReason::Timeout);
        assert!(w.record(&failed).await.expect("record the failure"));
        let refused = without_picture(1, ThumbnailReason::Damaged);
        assert!(w.record(&refused).await.expect("the retry is refused"));
        assert_eq!(w.find(w.a, 1, SIZE).await, Some(refused));
        let newer = super::Thumbnail {
            decoder_version: 2,
            ..ready(1, 0x101)
        };
        assert!(w.record(&newer).await.expect("a newer decoder"));
        assert_eq!(w.find(w.a, 1, SIZE).await, Some(newer));
    }

    pub async fn a_ready_thumbnail_is_never_replaced(w: &World) {
        let made = ready(1, 0x101);
        assert!(w.record(&made).await.expect("record"));
        let later = without_picture(1, ThumbnailReason::Error);
        assert!(!w.record(&later).await.expect("a failure later"));
        assert!(!w.record(&ready(1, 0x102)).await.expect("another picture"));
        assert_eq!(w.find(w.a, 1, SIZE).await, Some(made), "the picture stays");
    }

    pub async fn each_size_has_its_own_record(w: &World) {
        let small = ThumbnailSize::new(256).expect("a size");
        let big = ready(1, 0x101);
        let other = super::Thumbnail {
            size: small,
            ..without_picture(1, ThumbnailReason::TooLarge)
        };
        assert!(w.record(&big).await.expect("record"));
        assert!(w.record(&other).await.expect("record the other size"));
        assert_eq!(w.find(w.a, 1, SIZE).await, Some(big));
        assert_eq!(w.find(w.a, 1, small).await, Some(other));
        assert_eq!(w.sources(w.a, 10).await, [blob(1)], "one source");
    }

    pub async fn dropping_a_source_returns_every_size_and_leaves_the_others(w: &World) {
        let small = ThumbnailSize::new(256).expect("a size");
        let first = [
            ready(1, 0x101),
            super::Thumbnail {
                size: small,
                ..without_picture(1, ThumbnailReason::Damaged)
            },
        ];
        let kept = [
            ready(2, 0x102),
            without_picture(3, ThumbnailReason::Timeout),
        ];
        w.record_all(&first).await;
        w.record_all(&kept).await;
        let mut expected = first.to_vec();
        expected.sort_by_key(|t| (t.source, t.size));
        assert_eq!(w.drop_sources(w.a, &[1, 4]).await, expected);
        assert_eq!(w.find(w.a, 1, small).await, None);
        assert_eq!(w.find(w.a, 2, SIZE).await, Some(kept[0]));
        assert_eq!(w.sources(w.a, 10).await, [blob(2), blob(3)]);
        assert_eq!(w.drop_sources(w.a, &[1]).await, [], "twice");
        // The picture is free for another thumbnail once its record is gone.
        w.record_all(&[ready(4, 0x101)]).await;
    }

    pub async fn sources_are_listed_in_id_order_by_pages(w: &World) {
        for source in [5, 2, 6, 1, 3] {
            let thumbnail = without_picture(source, ThumbnailReason::Unsupported);
            assert!(w.record(&thumbnail).await.expect("record"));
        }
        let all: Vec<_> = [1, 2, 3, 5, 6].into_iter().map(blob).collect();
        for limit in [1, 2, 5, 10] {
            assert_eq!(w.sources(w.a, limit).await, all, "pages of {limit}");
        }
    }

    pub async fn another_tenant_sees_and_drops_nothing(w: &World) {
        let made = ready(1, 0x101);
        w.record_all(&[made]).await;
        assert_eq!(w.find(w.b, 1, SIZE).await, None);
        assert_eq!(w.sources(w.b, 10).await, []);
        assert_eq!(w.drop_sources(w.b, &[1]).await, []);
        assert_eq!(w.find(w.a, 1, SIZE).await, Some(made), "still there");
        let theirs = super::Thumbnail {
            tenant: w.b,
            source: blob(0x201),
            ..without_picture(0, ThumbnailReason::Damaged)
        };
        w.record_all(&[theirs]).await;
        assert_eq!(w.sources(w.a, 10).await, [blob(1)]);
        assert_eq!(w.sources(w.b, 10).await, [blob(0x201)]);
    }

    pub async fn both_blobs_must_be_the_tenants(w: &World) {
        let cases = [
            (
                "an unknown source",
                without_picture(9, ThumbnailReason::Damaged),
            ),
            (
                "another tenant's source",
                without_picture(0x201, ThumbnailReason::Damaged),
            ),
            ("an unknown picture", ready(1, 0x999)),
            ("another tenant's picture", ready(1, 0x301)),
            ("the source as its own picture", ready(1, 1)),
        ];
        for (what, thumbnail) in cases {
            assert!(w.record(&thumbnail).await.is_err(), "{what}");
        }
        assert_eq!(w.sources(w.a, 10).await, [], "nothing was recorded");
    }

    pub async fn a_picture_belongs_to_one_thumbnail(w: &World) {
        assert!(w.record(&ready(1, 0x101)).await.expect("record"));
        assert!(w.record(&ready(2, 0x101)).await.is_err(), "shared picture");
        assert_eq!(w.find(w.a, 2, SIZE).await, None);
    }

    /// TH8: the keys do not cascade, so GC cannot delete either blob before `drop_thumbnails`.
    pub async fn a_blob_with_a_record_cannot_be_collected(w: &World) {
        w.record_all(&[ready(1, 0x101)]).await;
        for picked in [1, 0x101] {
            assert!(
                w.collect(picked).await.is_err(),
                "{picked:#x} is still named"
            );
        }
        assert_eq!(w.drop_sources(w.a, &[1]).await, [ready(1, 0x101)]);
        for picked in [1, 0x101] {
            let collected = w.collect(picked).await;
            assert!(collected.expect("collect"), "{picked:#x} once dropped");
        }
    }

    /// TH8: the job's commit stores a picture only for a source that is active and referenced.
    pub async fn a_source_may_have_a_thumbnail_while_active_and_referenced(w: &World) {
        let first = KekVersion::FIRST;
        assert!(!w.may_store(w.a, 1, first).await, "unreferenced");
        let (a, b) = (w.a, w.b);
        w.change(|tx| {
            Box::pin(async move {
                for n in [1, 2] {
                    tx.blobs().add_refs(a, blob(n), 1).await?;
                }
                tx.blobs().add_refs(b, blob(0x201), 1).await?;
                tx.blobs().destroy(a, blob(2)).await
            })
        })
        .await;
        let cases = [
            (w.a, 1, first, true, "active and referenced"),
            (w.a, 2, first, false, "shredded"),
            (w.a, 9, first, false, "unknown"),
            (w.a, 0x201, first, false, "another tenant's"),
            (w.b, 0x201, first, true, "the other tenant's own"),
            (w.a, 1, first.next(), false, "an unknown KEK"),
        ];
        for (tenant, source, kek, expected, what) in cases {
            assert_eq!(w.may_store(tenant, source, kek).await, expected, "{what}");
        }
    }

    /// TH8: nor once a KEK that wraps the source's key or the picture's is destroyed (a tenant
    /// shred), even when the picture was wrapped by the fresh KEK the shred activated.
    pub async fn a_source_under_a_destroyed_kek_may_have_no_thumbnail(w: &World) {
        let (a, b, first) = (w.a, w.b, KekVersion::FIRST);
        let fresh = super::TenantKek {
            tenant: a,
            version: first.next(),
            wrapped: Some(vec![2]),
            kms_key_id: "master".into(),
            state: KekState::Active,
            created_at: super::AT,
        };
        w.change(|tx| {
            Box::pin(async move {
                tx.blobs().add_refs(a, blob(1), 1).await?;
                tx.blobs().add_refs(b, blob(0x201), 1).await?;
                tx.tenants()
                    .set_kek_state(a, first, KekState::Destroyed)
                    .await?;
                tx.tenants().insert_kek(&fresh).await
            })
        })
        .await;
        assert!(!w.may_store(w.a, 1, first).await, "under a destroyed KEK");
        assert!(
            !w.may_store(w.a, 1, first.next()).await,
            "the source's KEK is destroyed"
        );
        assert!(
            w.may_store(w.b, 0x201, first).await,
            "the other tenant's KEK stays"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::fakes::{FakeClock, FakeUnitOfWork};
    use crate::uow::UnitOfWork;

    crate::thumbnail_contract_tests!(async {
        let clock = Arc::new(FakeClock::default());
        let uow: Arc<dyn UnitOfWork> = Arc::new(FakeUnitOfWork::new(clock.clone()));
        Some((uow, clock))
    });
}
