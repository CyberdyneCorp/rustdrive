//! The contract every [`InsightRepo`](crate::ports::InsightRepo),
//! [`AiConsentRepo`](crate::ports::AiConsentRepo) and [`AiUsageRepo`](crate::ports::AiUsageRepo)
//! passes (AI pipeline task 2.4).
//!
//! One list of cases, expanded by [`ai_contract_tests!`](crate::ai_contract_tests) into one test
//! per case, runs on the fakes (this crate's tests) and on `PostgreSQL`
//! (`crates/adapters/postgres/tests/ai.rs`). Each case gets a fresh database with [`World`],
//! seeded through the ports: the files of the retention contract's world and a second tenant.

use std::sync::Arc;

use rustdrive_domain::{
    AiConsent, AiProvider, AiProviderId, BlobId, Insight, InsightOutcome, InsightReason,
    InsightRequest, KekState, KekVersion, NodeId, NoticeHash, SubjectId, TenantId, Timestamp,
    TokenUsage, Trash, VersionId,
};
use time::macros::datetime;
use time::{Date, Duration};
use uuid::Uuid;

use crate::AppError;
use crate::ports::AiDailyUsage;
use crate::retention::contract::{self as files, insert_blob, insert_tenant};
use crate::uow::{Tx, UnitOfWork};

const AT: Timestamp = datetime!(2026-12-22 12:00 UTC);
/// How long a waiting record of [`without_document`] waits.
const WAIT: std::time::Duration = std::time::Duration::from_mins(5);

/// Expands into one `#[tokio::test]` per contract case. `$database` is a future of
/// `Option<(Arc<dyn UnitOfWork>, guard)>` on an empty database, with whatever keeps it alive;
/// `None` skips (no database configured).
#[macro_export]
macro_rules! ai_contract_tests {
    ($database:expr) => {
        $crate::ai_contract_tests!(@cases $database;
            nothing_is_known_at_first,
            a_document_is_recorded_as_it_was_made,
            every_reason_is_kept_with_its_state,
            a_new_attempt_replaces_all_but_a_document,
            dropping_returns_the_records_and_leaves_the_others,
            sources_are_listed_in_id_order_by_pages,
            another_tenant_sees_and_drops_nothing,
            a_record_that_breaks_a_rule_is_refused,
            a_blob_with_insights_cannot_be_collected,
            a_source_may_have_insights_while_active_and_referenced,
            a_shredded_tenant_may_have_no_insights,
            waiting_records_are_due_at_their_time,
            waiting_records_are_due_under_a_consent_in_force,
            waiting_records_are_counted_whatever_the_consent,
            insights_no_file_holds_are_listed_by_pages,
            confidential_files_are_not_eligible,
            files_below_a_confidential_folder_are_told_at_once,
            a_quarantined_file_is_not_eligible_and_a_trashed_one_is,
            a_consent_is_recorded_as_it_was_given,
            a_consent_is_withdrawn_once_and_given_again,
            a_consent_is_its_tenants_own,
            lapses_are_dated_once,
            a_lapse_ends_when_the_provider_or_the_consent_matches,
            a_lapsed_consent_expires_after_its_grace,
            a_withdrawn_consent_expires_until_no_insights_are_left,
            files_are_counted_up_to_the_daily_limit,
            each_tenant_and_day_has_its_own_count,
            tokens_add_up_per_tenant_and_day);
    };
    (@cases $database:expr; $($case:ident),+) => {
        $(
            #[tokio::test]
            async fn $case() {
                let Some((uow, _guard)) = $database.await else { return };
                let world = $crate::insights::contract::World::seed(uow).await;
                $crate::insights::contract::cases::$case(&world).await;
            }
        )+
    };
}

/// Blob `n`.
fn blob(n: u128) -> BlobId {
    files::blob_id(n)
}

/// Tenant A has the drives and files of the retention contract, whose contents are blobs 1 to 4,
/// and blobs 5 to 8 and 0x101 to 0x108 that no file holds. Tenant B has blobs 0x201 and 0x202
/// and no file.
#[derive(Debug)]
pub struct World {
    pub files: files::World,
    pub a: TenantId,
    pub b: TenantId,
}

impl World {
    /// Seeds both tenants on an empty database.
    pub async fn seed(uow: Arc<dyn UnitOfWork>) -> Self {
        let files = files::World::seed(uow).await;
        let (a, b) = (files.tenant, TenantId::from_uuid(Uuid::from_u128(0x7F)));
        let mut tx = files.uow.begin().await.expect("begin");
        insert_tenant(tx.as_mut(), b, "t7f").await;
        for n in (5..=8).chain(0x101..=0x108) {
            insert_blob(tx.as_mut(), a, n).await;
        }
        for n in [0x201, 0x202] {
            insert_blob(tx.as_mut(), b, n).await;
        }
        tx.commit().await.expect("commit the seed");
        Self { files, a, b }
    }

    async fn begin(&self) -> Box<dyn Tx> {
        self.files.uow.begin().await.expect("begin")
    }

    /// Records `insight` in a transaction of its own.
    pub async fn record(&self, insight: &Insight) -> Result<bool, AppError> {
        let mut tx = self.begin().await;
        let recorded = tx.insights().record(insight).await?;
        tx.commit().await?;
        Ok(recorded)
    }

    /// Records each of `insights`, all of which are new.
    pub async fn record_all(&self, insights: &[Insight]) {
        for insight in insights {
            let recorded = self.record(insight).await;
            assert!(recorded.expect("record"), "{insight:?}");
        }
    }

    async fn find(&self, tenant: TenantId, source: u128) -> Option<Insight> {
        let mut tx = self.begin().await;
        let found = tx.insights().find(tenant, blob(source)).await;
        found.expect("find")
    }

    /// Which of `ids` lie below a confidential folder, in ID order.
    async fn below_confidential(&self, tenant: TenantId, ids: &[NodeId]) -> Vec<NodeId> {
        let mut tx = self.begin().await;
        let below = tx.tree().below_confidential(tenant, ids).await;
        let mut below = below.expect("below_confidential");
        below.sort();
        below
    }

    /// Drops the records of `sources` and commits.
    async fn drop_sources(&self, tenant: TenantId, sources: &[u128]) -> Vec<Insight> {
        let ids: Vec<BlobId> = sources.iter().copied().map(blob).collect();
        let mut tx = self.begin().await;
        let dropped = tx.insights().drop_by_source(tenant, &ids).await;
        let mut dropped = dropped.expect("drop_by_source");
        tx.commit().await.expect("commit");
        dropped.sort_by_key(|i| i.source);
        dropped
    }

    /// Every source of `tenant` with a record, read in pages of `limit`.
    async fn sources(&self, tenant: TenantId, limit: u16) -> Vec<BlobId> {
        let mut tx = self.begin().await;
        let (mut all, mut after) = (Vec::new(), None);
        loop {
            let page = tx.insights().sources(tenant, after, limit).await;
            let page = page.expect("sources");
            assert!(page.len() <= usize::from(limit));
            let Some(last) = page.last().copied() else {
                return all;
            };
            all.extend(page);
            after = Some(last);
        }
    }

    /// Claims blob `n` of tenant A for collection and deletes its row: blob GC's last step.
    async fn collect(&self, n: u128) -> Result<bool, AppError> {
        let mut tx = self.begin().await;
        let claimed = tx.blobs().claim_for_collection(self.a, &[blob(n)]).await?;
        assert_eq!(claimed, [blob(n)], "{n:#x} is unreferenced");
        let finished = tx.blobs().finish_collection(self.a, blob(n)).await?;
        tx.commit().await?;
        Ok(finished)
    }

    async fn may_store(&self, tenant: TenantId, source: u128, kek: KekVersion) -> bool {
        let mut tx = self.begin().await;
        let locked = tx.insights().lock_source(tenant, blob(source), kek).await;
        locked.expect("lock_source")
    }

    pub async fn due(&self, now: Timestamp, limit: u16) -> Vec<BlobId> {
        let mut tx = self.begin().await;
        let due = tx
            .insights()
            .waiting_due(&provider("gateway", "n"), now, limit)
            .await;
        due.expect("waiting_due").iter().map(|i| i.source).collect()
    }

    /// The sources no eligible file holds, read in pages of `limit`.
    pub async fn ineligible(&self, limit: u16) -> Vec<(TenantId, BlobId)> {
        let mut tx = self.begin().await;
        let (mut all, mut after) = (Vec::new(), None);
        loop {
            let page = tx.insights().without_eligible_file(after, limit).await;
            let page = page.expect("without_eligible_file");
            assert!(page.len() <= usize::from(limit));
            let Some(last) = page.last().copied() else {
                return all;
            };
            all.extend(page);
            after = Some(last);
        }
    }

    /// Adds a reference to blob `n`, as a file's version does.
    async fn reference(&self, tenant: TenantId, n: u128) {
        let mut tx = self.begin().await;
        let added = tx.blobs().add_refs(tenant, blob(n), 1).await;
        added.expect("add_refs");
        tx.commit().await.expect("commit");
    }

    /// Destroys the key of tenant A's blob `n`.
    async fn shred(&self, n: u128) {
        let mut tx = self.begin().await;
        let destroyed = tx.blobs().destroy(self.a, blob(n)).await;
        destroyed.expect("destroy");
        tx.commit().await.expect("commit");
    }

    async fn shred_tenant_a(&self) {
        let (mut tx, first) = (self.begin().await, KekVersion::FIRST);
        let destroyed = tx
            .tenants()
            .set_kek_state(self.a, first, KekState::Destroyed)
            .await;
        destroyed.expect("set_kek_state");
        tx.commit().await.expect("commit");
    }

    /// Records that tenant A's `sources` have no text.
    async fn record_without_text(&self, sources: &[u128]) {
        for source in sources {
            let record = without_document(self.a, *source, InsightReason::NoText);
            self.record_all(&[record]).await;
        }
    }

    /// Quarantines `other/c.txt` (content 3) and trashes `p.txt` (content 4).
    async fn hide_c_and_trash_p(&self) {
        let mut tx = self.begin().await;
        let hidden = tx.tree().quarantine(self.a, self.files.c).await;
        hidden.expect("quarantine");
        let trash = Trash {
            at: AT,
            by: user("dave"),
            root: self.files.p,
        };
        let trashed = tx.tree().trash_subtree(self.a, trash.root, &trash).await;
        trashed.expect("trash");
        tx.commit().await.expect("commit");
    }

    /// Both tenants consented to `gateway` with the notice `old`, and have a document.
    async fn consent_with_insights(&self) {
        let old = provider("gateway", "old");
        self.give(self.a, &old, AT).await;
        self.give(self.b, &old, AT).await;
        let made = [ready(self.a, 1, 0x101), ready(self.b, 0x201, 0x202)];
        self.record_all(&made).await;
    }

    async fn lapsed_at(&self, tenant: TenantId) -> Option<Timestamp> {
        self.consent(tenant).await.expect("a consent").lapsed_at
    }

    async fn set_confidential(&self, folder: NodeId, confidential: bool) {
        let mut tx = self.begin().await;
        let node = tx.tree().get(self.a, folder).await.expect("get");
        let mut node = node.expect("the folder");
        node.confidential = confidential;
        tx.tree().update(&node).await.expect("update");
        tx.commit().await.expect("commit");
    }

    pub async fn consent(&self, tenant: TenantId) -> Option<AiConsent> {
        let mut tx = self.begin().await;
        let found = tx.ai_consent().find(tenant).await.expect("find");
        let locked = tx.ai_consent().lock(tenant).await.expect("lock");
        assert_eq!(found, locked, "read the same with and without the lock");
        found
    }

    pub async fn give(&self, tenant: TenantId, to: &AiProvider, at: Timestamp) {
        let mut tx = self.begin().await;
        let given = tx.ai_consent().give(tenant, to, &user("admin"), at).await;
        given.expect("give");
        tx.commit().await.expect("commit");
    }

    pub async fn withdraw(&self, tenant: TenantId, at: Timestamp) -> bool {
        let mut tx = self.begin().await;
        let done = tx.ai_consent().withdraw(tenant, &user("eve"), at).await;
        tx.commit().await.expect("commit");
        done.expect("withdraw")
    }

    pub async fn mark_lapses(&self, current: &AiProvider, at: Timestamp) -> u64 {
        let mut tx = self.begin().await;
        let changed = tx.ai_consent().mark_lapses(current, at).await;
        tx.commit().await.expect("commit");
        changed.expect("mark_lapses")
    }

    pub async fn expired(&self, lapsed_by: Timestamp, limit: u16) -> Vec<TenantId> {
        let mut tx = self.begin().await;
        let expired = tx.ai_consent().expired(lapsed_by, limit).await;
        expired.expect("expired")
    }

    pub async fn take_file(&self, tenant: TenantId, day: Date, limit: u32) -> bool {
        let mut tx = self.begin().await;
        let taken = tx.ai_usage().take_file(tenant, day, limit).await;
        tx.commit().await.expect("commit");
        taken.expect("take_file")
    }

    async fn add_tokens(&self, tenant: TenantId, day: Date, input: u64, output: u64) {
        let mut tx = self.begin().await;
        let tokens = TokenUsage { input, output };
        let added = tx.ai_usage().add_tokens(tenant, day, tokens).await;
        added.expect("add_tokens");
        tx.commit().await.expect("commit");
    }

    /// `(day of December, files, input tokens, output tokens)` from day `from` to day `to`.
    pub async fn days(&self, tenant: TenantId, from: u8, to: u8) -> Vec<(u8, u64, u64, u64)> {
        let mut tx = self.begin().await;
        let days = tx.ai_usage().days(tenant, day(from), day(to)).await;
        let row = |u: AiDailyUsage| (u.day.day(), u.files, u.tokens.input, u.tokens.output);
        days.expect("days").into_iter().map(row).collect()
    }
}

/// Day `n` of December 2026.
pub fn day(n: u8) -> Date {
    Date::from_calendar_date(2026, time::Month::December, n).expect("a day of December")
}

fn user(name: &str) -> SubjectId {
    SubjectId::new(name)
}

pub fn provider(id: &str, notice: &str) -> AiProvider {
    AiProvider {
        id: AiProviderId::parse(id).expect("a valid provider ID"),
        notice: NoticeHash::of(notice),
    }
}

/// The record of `source` of `tenant` with the document `document`.
pub fn ready(tenant: TenantId, source: u128, document: u128) -> Insight {
    let outcome = InsightOutcome::Ready {
        document: blob(document),
        truncated: true,
    };
    Insight {
        models: vec!["vision-v1".into(), "chat-v1".into()],
        tokens: TokenUsage {
            input: 900,
            output: 80,
        },
        ..record_of(tenant, source, outcome)
    }
}

/// The record of an attempt on `source` of `tenant` that ended with `reason`.
pub fn without_document(tenant: TenantId, source: u128, reason: InsightReason) -> Insight {
    let request = InsightRequest {
        node: NodeId::from_uuid(Uuid::from_u128(0x11)),
        version: VersionId::from_uuid(Uuid::from_u128(0x1101)),
        by: user("alice"),
    };
    let outcome = InsightOutcome::without_document(reason, AT, WAIT, request);
    record_of(tenant, source, outcome)
}

fn record_of(tenant: TenantId, source: u128, outcome: InsightOutcome) -> Insight {
    Insight {
        tenant,
        source: blob(source),
        outcome,
        pipeline_version: 1,
        provider: AiProviderId::parse("gateway").expect("a valid provider ID"),
        models: Vec::new(),
        tokens: TokenUsage::default(),
        created_at: AT,
    }
}

/// The cases, in the order of [`ai_contract_tests!`](crate::ai_contract_tests).
pub mod cases {
    use rustdrive_domain::{
        AiConsent, AiProvider, Insight, InsightOutcome, InsightReason, KekVersion, Timestamp,
        Withdrawal,
    };

    use super::{AT, Duration, WAIT, World, blob, day, provider, ready, user, without_document};
    use crate::usecases::upload::below_confidential_folder;

    pub async fn nothing_is_known_at_first(w: &World) {
        assert_eq!(w.find(w.a, 1).await, None);
        assert_eq!(w.sources(w.a, 10).await, []);
        assert_eq!(w.drop_sources(w.a, &[1, 2]).await, []);
        assert_eq!(w.due(AT + WAIT, 10).await, []);
        assert_eq!(w.ineligible(10).await, []);
        assert_eq!(w.consent(w.a).await, None);
        assert_eq!(w.days(w.a, 1, 31).await, []);
    }

    pub async fn a_document_is_recorded_as_it_was_made(w: &World) {
        let made = ready(w.a, 1, 0x101);
        assert!(w.record(&made).await.expect("record"));
        assert_eq!(w.find(w.a, 1).await, Some(made));
        assert_eq!(w.find(w.a, 2).await, None, "another content");
    }

    pub async fn every_reason_is_kept_with_its_state(w: &World) {
        for reason in InsightReason::ALL.iter().copied() {
            let record = Insight {
                pipeline_version: 7,
                ..without_document(w.a, 1, reason)
            };
            assert!(w.record(&record).await.expect("record"), "{reason}");
            assert_eq!(w.find(w.a, 1).await, Some(record), "{reason}");
        }
    }

    pub async fn a_new_attempt_replaces_all_but_a_document(w: &World) {
        let made = ready(w.a, 1, 0x101);
        w.record_all(&[
            without_document(w.a, 1, InsightReason::GatewayDown),
            without_document(w.a, 1, InsightReason::BadAnswer),
            without_document(w.a, 1, InsightReason::NoText),
            made.clone(),
        ])
        .await;
        let later = [
            ready(w.a, 1, 0x102),
            without_document(w.a, 1, InsightReason::Error),
        ];
        for attempt in later {
            assert!(!w.record(&attempt).await.expect("record"), "{attempt:?}");
            assert_eq!(w.find(w.a, 1).await, Some(made.clone()));
        }
    }

    pub async fn dropping_returns_the_records_and_leaves_the_others(w: &World) {
        let first = [
            ready(w.a, 1, 0x101),
            without_document(w.a, 3, InsightReason::GatewayBusy),
        ];
        let kept = ready(w.a, 2, 0x102);
        w.record_all(&first).await;
        w.record_all(std::slice::from_ref(&kept)).await;
        assert_eq!(w.drop_sources(w.a, &[1, 3, 4]).await, first);
        assert_eq!(w.find(w.a, 1).await, None);
        assert_eq!(w.find(w.a, 2).await, Some(kept));
        assert_eq!(w.drop_sources(w.a, &[1]).await, [], "twice");
        // The document is free for another record once its own is gone.
        w.record_all(&[ready(w.a, 4, 0x101)]).await;
    }

    pub async fn sources_are_listed_in_id_order_by_pages(w: &World) {
        for source in [5, 2, 6, 1, 3] {
            let record = without_document(w.a, source, InsightReason::Unsupported);
            assert!(w.record(&record).await.expect("record"));
        }
        let all: Vec<_> = [1, 2, 3, 5, 6].into_iter().map(blob).collect();
        for limit in [1, 2, 5, 10] {
            assert_eq!(w.sources(w.a, limit).await, all, "pages of {limit}");
        }
    }

    pub async fn another_tenant_sees_and_drops_nothing(w: &World) {
        let made = ready(w.a, 1, 0x101);
        w.record_all(std::slice::from_ref(&made)).await;
        assert_eq!(w.find(w.b, 1).await, None);
        assert_eq!(w.sources(w.b, 10).await, []);
        assert_eq!(w.drop_sources(w.b, &[1]).await, []);
        assert_eq!(w.find(w.a, 1).await, Some(made), "still there");
        w.record_all(&[ready(w.b, 0x201, 0x202)]).await;
        assert_eq!(w.sources(w.a, 10).await, [blob(1)]);
        assert_eq!(w.sources(w.b, 10).await, [blob(0x201)]);
    }

    pub async fn a_record_that_breaks_a_rule_is_refused(w: &World) {
        let unsupported = |source| without_document(w.a, source, InsightReason::Unsupported);
        let nameless = Insight {
            models: Vec::new(),
            ..ready(w.a, 1, 0x101)
        };
        let versionless = Insight {
            pipeline_version: 0,
            ..unsupported(1)
        };
        let misfiled = Insight {
            outcome: InsightOutcome::Refused {
                reason: InsightReason::GatewayDown,
            },
            ..unsupported(1)
        };
        let cases = [
            ("an unknown source", unsupported(0x999)),
            ("another tenant's source", unsupported(0x201)),
            ("an unknown document", ready(w.a, 1, 0x999)),
            ("another tenant's document", ready(w.a, 1, 0x202)),
            ("the source as its own document", ready(w.a, 1, 1)),
            ("a document no model made", nameless),
            ("no pipeline version", versionless),
            ("a reason of another state", misfiled),
        ];
        for (what, record) in cases {
            assert!(w.record(&record).await.is_err(), "{what}");
        }
        assert_eq!(w.sources(w.a, 10).await, [], "nothing was recorded");
        w.record_all(&[ready(w.a, 1, 0x101)]).await;
        let shared = w.record(&ready(w.a, 2, 0x101)).await;
        assert!(shared.is_err(), "a document belongs to one record");
    }

    /// AI10: the keys do not cascade, so GC cannot delete either blob before the record.
    pub async fn a_blob_with_insights_cannot_be_collected(w: &World) {
        let made = ready(w.a, 5, 0x101);
        w.record_all(std::slice::from_ref(&made)).await;
        for picked in [5, 0x101] {
            assert!(
                w.collect(picked).await.is_err(),
                "{picked:#x} is still named"
            );
        }
        assert_eq!(w.drop_sources(w.a, &[5]).await, [made]);
        for picked in [5, 0x101] {
            let collected = w.collect(picked).await;
            assert!(collected.expect("collect"), "{picked:#x} once dropped");
        }
    }

    /// AI10: a result is stored only for a source that is active and referenced.
    pub async fn a_source_may_have_insights_while_active_and_referenced(w: &World) {
        let first = KekVersion::FIRST;
        assert!(!w.may_store(w.a, 5, first).await, "unreferenced");
        w.reference(w.a, 5).await;
        w.reference(w.a, 6).await;
        w.reference(w.b, 0x201).await;
        w.shred(6).await;
        let cases = [
            (w.a, 5, first, true, "active and referenced"),
            (w.a, 6, first, false, "shredded"),
            (w.a, 0x999, first, false, "unknown"),
            (w.a, 0x201, first, false, "another tenant's"),
            (w.b, 0x201, first, true, "the other tenant's own"),
            (w.a, 5, first.next(), false, "an unknown KEK"),
        ];
        for (tenant, source, kek, expected, what) in cases {
            assert_eq!(w.may_store(tenant, source, kek).await, expected, "{what}");
        }
    }

    pub async fn a_shredded_tenant_may_have_no_insights(w: &World) {
        let first = KekVersion::FIRST;
        w.reference(w.a, 5).await;
        w.reference(w.b, 0x201).await;
        w.shred_tenant_a().await;
        assert!(!w.may_store(w.a, 5, first).await, "the shredded tenant");
        assert!(w.may_store(w.b, 0x201, first).await, "the other tenant");
    }

    pub async fn waiting_records_are_due_at_their_time(w: &World) {
        let later = |record: Insight| match record.outcome {
            InsightOutcome::Waiting {
                reason,
                retry_at,
                request,
            } => Insight {
                outcome: InsightOutcome::Waiting {
                    reason,
                    retry_at: retry_at + Duration::minutes(1),
                    request,
                },
                ..record
            },
            _ => record,
        };
        w.record_all(&[
            later(without_document(w.a, 1, InsightReason::GatewayBusy)),
            without_document(w.b, 0x201, InsightReason::GatewayRefused),
            without_document(w.a, 3, InsightReason::GatewayDown),
            without_document(w.a, 4, InsightReason::BadAnswer),
            without_document(w.a, 5, InsightReason::Unsupported),
            ready(w.a, 6, 0x101),
        ])
        .await;
        let due = AT + WAIT;
        for tenant in [w.a, w.b] {
            w.give(tenant, &provider("gateway", "n"), AT).await;
        }
        assert_eq!(w.due(due - Duration::seconds(1), 10).await, []);
        let first = [blob(3), blob(0x201)];
        assert_eq!(w.due(due, 10).await, first, "both tenants' due ones");
        let all = [blob(3), blob(0x201), blob(1)];
        let hours = due + Duration::hours(2);
        assert_eq!(w.due(hours, 10).await, all, "the longest due first");
        assert_eq!(w.due(hours, 1).await, all[..1]);
    }

    /// AI15: a tenant whose consent is not in force neither sends nor takes others' places.
    pub async fn waiting_records_are_due_under_a_consent_in_force(w: &World) {
        let down = |tenant, source| without_document(tenant, source, InsightReason::GatewayDown);
        w.record_all(&[down(w.a, 3), down(w.b, 0x201)]).await;
        let due = AT + WAIT;
        let current = provider("gateway", "n");
        assert_eq!(w.due(due, 10).await, [], "nobody consented");
        w.give(w.a, &current, AT).await;
        w.give(w.b, &provider("gateway", "another"), AT).await;
        assert_eq!(w.due(due, 10).await, [blob(3)], "b's consent lapsed");
        w.give(w.b, &current, AT).await;
        assert_eq!(w.due(due, 10).await, [blob(3), blob(0x201)]);
        assert!(w.withdraw(w.a, AT).await);
        assert_eq!(w.due(due, 10).await, [blob(0x201)], "a withdrew");
    }

    pub async fn waiting_records_are_counted_whatever_the_consent(w: &World) {
        w.record_all(&[
            without_document(w.a, 3, InsightReason::GatewayDown),
            without_document(w.b, 0x201, InsightReason::GatewayBusy),
            without_document(w.a, 4, InsightReason::BadAnswer),
        ])
        .await;
        let mut tx = w.begin().await;
        assert_eq!(tx.insights().count_waiting().await.expect("count"), 2);
    }

    pub async fn insights_no_file_holds_are_listed_by_pages(w: &World) {
        w.record_without_text(&[1, 2, 3, 4, 5]).await;
        w.record_all(&[ready(w.b, 0x201, 0x202)]).await;
        let expected = [(w.a, blob(5)), (w.b, blob(0x201))];
        for limit in [1, 2, 10] {
            assert_eq!(w.ineligible(limit).await, expected, "pages of {limit}");
        }
    }

    /// AI10 and P36: what is confidential, at any depth, loses its insights unless another file
    /// holds the content. Content 1 is in `docs/` and in `docs/sub/`, 2 in `docs/`.
    pub async fn confidential_files_are_not_eligible(w: &World) {
        w.record_without_text(&[1, 2, 3]).await;
        w.set_confidential(w.files.sub, true).await;
        assert_eq!(w.ineligible(10).await, [], "1 has another file");
        w.set_confidential(w.files.docs, true).await;
        let expected = [(w.a, blob(1)), (w.a, blob(2))];
        assert_eq!(w.ineligible(10).await, expected, "1 in a subfolder too");
        w.set_confidential(w.files.docs, false).await;
        assert_eq!(w.ineligible(10).await, []);
    }

    /// `canDescribe` of a listing asks this for a page of files: it says what the ancestors of
    /// each say, and nothing of another tenant's.
    pub async fn files_below_a_confidential_folder_are_told_at_once(w: &World) {
        let ids = [
            w.files.team,
            w.files.docs,
            w.files.sub,
            w.files.a,
            w.files.c,
        ];
        assert_eq!(w.below_confidential(w.a, &ids).await, []);
        w.set_confidential(w.files.docs, true).await;
        let below = w.below_confidential(w.a, &ids).await;
        let mut expected = Vec::new();
        for id in ids {
            let mut tx = w.begin().await;
            let below = below_confidential_folder(tx.tree(), w.a, id).await;
            expected.extend(below.expect("below_confidential_folder").then_some(id));
        }
        assert!(expected.contains(&w.files.sub) && expected.contains(&w.files.a));
        assert!(!expected.contains(&w.files.docs), "itself is not below it");
        expected.sort();
        assert_eq!(below, expected);
        assert_eq!(w.below_confidential(w.b, &ids).await, []);
        assert_eq!(w.below_confidential(w.a, &[]).await, []);
    }

    pub async fn a_quarantined_file_is_not_eligible_and_a_trashed_one_is(w: &World) {
        w.record_without_text(&[3, 4]).await;
        w.hide_c_and_trash_p().await;
        assert_eq!(w.ineligible(10).await, [(w.a, blob(3))], "4 may come back");
    }

    pub async fn a_consent_is_recorded_as_it_was_given(w: &World) {
        let gateway = provider("gateway", "Kept nowhere.");
        w.give(w.a, &gateway, AT).await;
        assert_eq!(w.consent(w.a).await, Some(given(w, gateway, AT)));
        let elsewhere = provider("other", "Kept for a day.");
        let later = AT + Duration::days(1);
        w.give(w.a, &elsewhere, later).await;
        let expected = given(w, elsewhere, later);
        assert_eq!(w.consent(w.a).await, Some(expected), "given anew");
    }

    pub async fn a_consent_is_withdrawn_once_and_given_again(w: &World) {
        let gateway = provider("gateway", "Kept nowhere.");
        assert!(!w.withdraw(w.a, AT).await, "there is none");
        w.give(w.a, &gateway, AT).await;
        let later = AT + Duration::hours(1);
        assert!(w.withdraw(w.a, later).await);
        assert!(!w.withdraw(w.a, later + Duration::hours(1)).await, "twice");
        let withdrawn = AiConsent {
            withdrawn: Some(Withdrawal {
                by: user("eve"),
                at: later,
            }),
            ..given(w, gateway.clone(), AT)
        };
        assert_eq!(w.consent(w.a).await, Some(withdrawn), "the first stays");
        w.give(w.a, &gateway, later).await;
        assert_eq!(w.consent(w.a).await, Some(given(w, gateway, later)));
    }

    /// The consent [`World::give`] records for tenant A.
    fn given(w: &World, provider: AiProvider, at: Timestamp) -> AiConsent {
        AiConsent {
            tenant: w.a,
            provider,
            given_by: user("admin"),
            given_at: at,
            withdrawn: None,
            lapsed_at: None,
        }
    }

    pub async fn a_consent_is_its_tenants_own(w: &World) {
        w.give(w.a, &provider("gateway", "n"), AT).await;
        assert_eq!(w.consent(w.b).await, None);
        assert!(!w.withdraw(w.b, AT).await);
        let kept = w.consent(w.a).await.expect("the consent");
        assert_eq!(kept.withdrawn, None);
    }

    pub async fn lapses_are_dated_once(w: &World) {
        let (old, new) = (provider("gateway", "old"), provider("gateway", "new"));
        w.give(w.a, &old, AT).await;
        w.give(w.b, &old, AT).await;
        assert!(w.withdraw(w.b, AT).await);
        assert_eq!(w.mark_lapses(&old, AT).await, 0, "nothing changed");
        let later = AT + Duration::days(1);
        assert_eq!(w.mark_lapses(&new, AT).await, 1, "not the withdrawn one");
        assert_eq!(w.mark_lapses(&new, later).await, 0, "dated already");
        assert_eq!(w.lapsed_at(w.a).await, Some(AT));
        assert_eq!(w.lapsed_at(w.b).await, None);
    }

    pub async fn a_lapse_ends_when_the_provider_or_the_consent_matches(w: &World) {
        let (old, new) = (provider("gateway", "old"), provider("other", "old"));
        w.give(w.a, &old, AT).await;
        assert_eq!(w.mark_lapses(&new, AT).await, 1);
        assert_eq!(w.mark_lapses(&old, AT).await, 1, "configured back");
        assert_eq!(w.lapsed_at(w.a).await, None);
        assert_eq!(w.mark_lapses(&new, AT).await, 1);
        w.give(w.a, &new, AT).await;
        assert_eq!(w.lapsed_at(w.a).await, None, "given for the new one");
    }

    pub async fn a_lapsed_consent_expires_after_its_grace(w: &World) {
        let before = AT - Duration::seconds(1);
        w.consent_with_insights().await;
        assert_eq!(w.expired(AT, 10).await, [], "both in force");
        assert_eq!(w.mark_lapses(&provider("gateway", "new"), AT).await, 2);
        assert_eq!(w.expired(before, 10).await, [], "lapsed too recently");
        assert_eq!(w.expired(AT, 10).await, [w.a, w.b]);
        assert_eq!(w.expired(AT, 1).await, [w.a]);
    }

    pub async fn a_withdrawn_consent_expires_until_no_insights_are_left(w: &World) {
        w.consent_with_insights().await;
        assert!(w.withdraw(w.b, AT).await);
        let before = AT - Duration::seconds(1);
        assert_eq!(w.expired(before, 10).await, [w.b], "at once");
        w.drop_sources(w.b, &[0x201]).await;
        assert_eq!(w.expired(before, 10).await, [], "nothing left");
    }

    pub async fn files_are_counted_up_to_the_daily_limit(w: &World) {
        let cases = [
            (0, false, "a limit of none"),
            (2, true, "the first"),
            (2, true, "the second"),
            (2, false, "at the limit"),
            (3, true, "a raised limit"),
        ];
        for (limit, expected, what) in cases {
            assert_eq!(w.take_file(w.a, day(22), limit).await, expected, "{what}");
        }
        assert_eq!(w.days(w.a, 1, 31).await, [(22, 3, 0, 0)]);
    }

    pub async fn each_tenant_and_day_has_its_own_count(w: &World) {
        for (tenant, on) in [(w.a, 22), (w.a, 23), (w.b, 22)] {
            assert!(w.take_file(tenant, day(on), 1).await, "{tenant} on {on}");
        }
        assert_eq!(w.days(w.a, 1, 31).await, [(22, 1, 0, 0), (23, 1, 0, 0)]);
        assert_eq!(w.days(w.b, 1, 31).await, [(22, 1, 0, 0)]);
    }

    pub async fn tokens_add_up_per_tenant_and_day(w: &World) {
        w.add_tokens(w.a, day(22), 900, 80).await;
        assert!(w.take_file(w.a, day(22), 5).await);
        w.add_tokens(w.a, day(22), 100, 20).await;
        w.add_tokens(w.a, day(24), 7, 0).await;
        w.add_tokens(w.b, day(22), 1, 1).await;
        let all = [(22, 1, 1000, 100), (24, 0, 7, 0)];
        assert_eq!(w.days(w.a, 1, 31).await, all);
        assert_eq!(w.days(w.a, 22, 23).await, all[..1], "both ends included");
        assert_eq!(w.days(w.a, 23, 24).await, all[1..]);
        assert_eq!(w.days(w.b, 1, 31).await, [(22, 0, 1, 1)]);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustdrive_domain::InsightReason;

    use super::{AT, WAIT, World, provider, without_document};
    use crate::fakes::{FakeClock, FakeResidency, FakeUnitOfWork};
    use crate::uow::UnitOfWork;

    crate::ai_contract_tests!(async {
        let clock = Arc::new(FakeClock::default());
        let uow: Arc<dyn UnitOfWork> = Arc::new(FakeUnitOfWork::new(clock.clone()));
        Some((uow, clock))
    });

    /// What `tests/ai.rs` checks on `PostgreSQL`, on the fakes.
    #[tokio::test]
    async fn the_sweep_leaves_a_moving_tenant_alone() {
        let uow = Arc::new(FakeUnitOfWork::new(Arc::new(FakeClock::default())));
        let w = World::seed(uow.clone()).await;
        w.give(w.b, &provider("gateway", "n"), AT).await;
        let waiting = without_document(w.b, 0x201, InsightReason::GatewayDown);
        w.record_all(&[waiting]).await;
        uow.set_residency(w.b, Some(FakeResidency::Fenced)).await;
        let new = provider("gateway", "new");
        assert_eq!(w.due(AT + WAIT, 10).await, []);
        assert_eq!(w.ineligible(10).await, []);
        assert_eq!(w.mark_lapses(&new, AT).await, 0);
        uow.set_residency(w.b, None).await;
        assert_eq!(w.due(AT + WAIT, 10).await.len(), 1);
        assert_eq!(w.ineligible(10).await.len(), 1);
        assert_eq!(w.mark_lapses(&new, AT).await, 1);
        assert_eq!(w.expired(AT, 10).await, [w.b]);
        uow.set_residency(w.b, Some(FakeResidency::Fenced)).await;
        assert_eq!(w.expired(AT, 10).await, []);
    }
}
