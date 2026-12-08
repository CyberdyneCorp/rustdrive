use std::collections::BTreeSet;

use rustdrive_domain::{ArweaveId, TenantId, Winston};
use uuid::Uuid;

use super::*;
use crate::fakes::{FakeArweave, FakeAuditLog};
use crate::ports::arweave::{
    DataItem, ItemData, ItemPage, ItemStatus, ManifestOptions, SiteItem, SiteSubmission, Submission,
};

const AT: Timestamp = time::macros::datetime!(2026-12-04 12:00 UTC);

fn tenant(n: u128) -> TenantId {
    TenantId::from_uuid(Uuid::from_u128(n))
}

fn checkpoint(tenant: TenantId, seq: i64) -> Checkpoint {
    let byte = u8::try_from(seq).unwrap_or(u8::MAX);
    Checkpoint {
        tenant,
        seq,
        entry_hash: vec![byte; 32],
        signature: vec![byte ^ 0xff; 64],
        kms_key_id: "rustdrive-audit".into(),
        at: AT,
    }
}

async fn log_with(checkpoints: &[Checkpoint]) -> FakeAuditLog {
    let log = FakeAuditLog::default();
    for c in checkpoints {
        log.add_checkpoint(c).await.unwrap();
    }
    log
}

/// Uploads the anchor of `checkpoint`, as the `audit.anchor` job does.
async fn anchor(arweave: &FakeArweave, checkpoint: &Checkpoint) {
    let item = DataItem {
        tags: anchor_tags(checkpoint.tenant, checkpoint.seq),
        data: ItemData::Bytes(anchor_body(checkpoint).unwrap()),
    };
    arweave.submit(vec![item]).await.unwrap();
}

#[test]
fn unchecked_is_never_ok_or_failed() {
    let ok = AnchorReport {
        checked: 2,
        ..AnchorReport::default()
    };
    assert_eq!(ok.status(), AnchorStatus::Ok);
    let failed = AnchorReport {
        mismatched: vec![7],
        ..ok.clone()
    };
    assert_eq!(failed.status().as_str(), "failed");
    let unchecked = AnchorReport {
        unchecked: true,
        ..failed
    };
    assert_eq!(unchecked.status().as_str(), "unchecked");
    assert_eq!(
        AnchorReport::unreachable().status(),
        AnchorStatus::Unchecked
    );
}

#[test]
fn an_anchor_holds_the_signed_head_and_no_entry_content() {
    let cp = checkpoint(tenant(1), 3);
    let body: Value = serde_json::from_slice(&anchor_body(&cp).unwrap()).unwrap();
    let keys: BTreeSet<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from(["tenant", "seq", "headHash", "signature", "kmsKeyId", "at"])
    );
    assert_eq!(body["headHash"], "03".repeat(32));
    assert_eq!(body["signature"], "fc".repeat(64));
    assert_eq!(body["seq"], 3);
    assert_eq!(body["at"], "2026-12-04T12:00:00Z");
    let tags = anchor_tags(cp.tenant, 3);
    for (name, value) in [
        ("App-Name", "Rustdrive"),
        ("Type", "audit-checkpoint"),
        ("Seq", "3"),
        ("Content-Type", "application/json"),
    ] {
        assert!(tags.contains(&Tag::new(name, value)), "{name}");
    }
    assert!(tags.contains(&Tag::new("Tenant", cp.tenant.to_string())));
}

#[tokio::test]
async fn matching_anchors_pass_and_are_counted() {
    let t = tenant(1);
    let cps = [checkpoint(t, 2), checkpoint(t, 5)];
    let (arweave, log) = (FakeArweave::default(), log_with(&cps).await);
    for cp in &cps {
        anchor(&arweave, cp).await;
    }
    // Another tenant's anchor is not this tenant's.
    anchor(&arweave, &checkpoint(tenant(2), 9)).await;
    let report = verify_anchors(&arweave, &log, t, &[2, 5]).await.unwrap();
    assert_eq!(report.status(), AnchorStatus::Ok, "{report:?}");
    assert_eq!(report.checked, 2);
}

#[tokio::test]
async fn a_rewritten_or_deleted_checkpoint_fails_naming_its_seq() {
    let t = tenant(1);
    let cps = [checkpoint(t, 2), checkpoint(t, 5), checkpoint(t, 8)];
    let arweave = FakeArweave::default();
    for cp in &cps {
        anchor(&arweave, cp).await;
    }
    // Seq 5's head hash rewritten, seq 8's checkpoint deleted.
    let mut rewritten = cps[1].clone();
    rewritten.entry_hash = vec![0xaa; 32];
    let log = log_with(&[cps[0].clone(), rewritten]).await;
    let report = verify_anchors(&arweave, &log, t, &[]).await.unwrap();
    assert_eq!(report.status(), AnchorStatus::Failed);
    assert_eq!(report.mismatched, [5, 8]);
    assert_eq!(report.checked, 3);
}

#[tokio::test]
async fn a_confirmed_anchor_the_gateway_lost_is_missing() {
    let t = tenant(1);
    let cps = [checkpoint(t, 2), checkpoint(t, 5)];
    let (arweave, log) = (FakeArweave::default(), log_with(&cps).await);
    anchor(&arweave, &cps[0]).await;
    anchor(&arweave, &cps[1]).await;
    let lost = arweave.items()[1].id.clone();
    arweave.forget(&lost);
    let report = verify_anchors(&arweave, &log, t, &[5, 2, 5]).await.unwrap();
    assert_eq!(report.status(), AnchorStatus::Failed);
    assert_eq!(report.missing, [5]);
    assert_eq!(report.mismatched, Vec::<i64>::new());
}

#[tokio::test]
async fn an_anchor_without_a_sequence_is_a_mismatch() {
    let t = tenant(1);
    let cp = checkpoint(t, 2);
    let (arweave, log) = (
        FakeArweave::default(),
        log_with(std::slice::from_ref(&cp)).await,
    );
    let mut tags = discovery_tags(t);
    tags.push(Tag::new("Seq", "two"));
    let item = DataItem {
        tags,
        data: ItemData::Bytes(anchor_body(&cp).unwrap()),
    };
    arweave.submit(vec![item]).await.unwrap();
    let report = verify_anchors(&arweave, &log, t, &[]).await.unwrap();
    assert_eq!(report.mismatched, [UNKNOWN_SEQ]);
}

#[tokio::test]
async fn an_unreachable_gateway_is_unchecked() {
    let t = tenant(1);
    let cp = checkpoint(t, 2);
    let (arweave, log) = (
        FakeArweave::default(),
        log_with(std::slice::from_ref(&cp)).await,
    );
    anchor(&arweave, &cp).await;
    arweave.go_down();
    let report = verify_anchors(&arweave, &log, t, &[2]).await.unwrap();
    assert_eq!(report, AnchorReport::unreachable());
}

/// How [`Paged`] pages the fake gateway's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paging {
    /// One item per page, the cursor moving on.
    OnePerPage,
    /// One item per page, but the second page repeats its cursor.
    StuckCursor,
    /// The first page answers; every later query fails.
    FailsAfterFirstPage,
}

/// The fake gateway, its query answer split into pages of one item.
#[derive(Debug)]
struct Paged {
    inner: FakeArweave,
    paging: Paging,
}

#[async_trait::async_trait]
impl ArweavePort for Paged {
    async fn price(&self, bytes: u64) -> Result<Winston, AppError> {
        self.inner.price(bytes).await
    }
    async fn submit(&self, items: Vec<DataItem>) -> Result<Submission, AppError> {
        self.inner.submit(items).await
    }
    async fn submit_site(
        &self,
        files: Vec<SiteItem>,
        manifest: ManifestOptions,
    ) -> Result<SiteSubmission, AppError> {
        self.inner.submit_site(files, manifest).await
    }
    async fn status(&self, submission: &Submission) -> Result<ItemStatus, AppError> {
        self.inner.status(submission).await
    }
    async fn fetch_item(&self, id: &ArweaveId) -> Result<Bytes, AppError> {
        self.inner.fetch_item(id).await
    }
    async fn query(&self, query: &ItemQuery) -> Result<ItemPage, AppError> {
        let index: usize = query.after.as_deref().map_or(0, |a| a.parse().unwrap());
        if index > 0 && self.paging == Paging::FailsAfterFirstPage {
            return Err(AppError::unavailable("the gateway timed out"));
        }
        let first = ItemQuery {
            after: None,
            ..query.clone()
        };
        // In sequence order, so the first page is the lowest sequence.
        let mut all = self.inner.query(&first).await?.items;
        all.sort_by_key(seq_of);
        let next = match self.paging {
            Paging::StuckCursor => Some(1),
            _ => Some(index + 1).filter(|n| *n < all.len()),
        };
        Ok(ItemPage {
            items: all.into_iter().skip(index).take(1).collect(),
            next: next.map(|n| n.to_string()),
        })
    }
    fn wallet_address(&self) -> Option<String> {
        self.inner.wallet_address()
    }
}

/// Three anchored checkpoints of tenant 1, the first one rewritten locally since.
async fn paged(paging: Paging) -> (Paged, FakeAuditLog) {
    let t = tenant(1);
    let cps = [checkpoint(t, 2), checkpoint(t, 5), checkpoint(t, 8)];
    let inner = FakeArweave::default();
    for cp in &cps {
        anchor(&inner, cp).await;
    }
    let mut rewritten = cps[0].clone();
    rewritten.entry_hash = vec![0xaa; 32];
    let log = log_with(&[rewritten, cps[1].clone(), cps[2].clone()]).await;
    (Paged { inner, paging }, log)
}

#[tokio::test]
async fn every_page_of_the_gateway_is_compared() {
    let (arweave, log) = paged(Paging::OnePerPage).await;
    let report = verify_anchors(&arweave, &log, tenant(1), &[5, 8])
        .await
        .unwrap();
    assert_eq!(report.checked, 3);
    assert_eq!(report.mismatched, [2]);
    assert_eq!(report.missing, Vec::<i64>::new(), "8 is on the last page");
}

#[tokio::test]
async fn a_cursor_that_does_not_move_ends_the_comparison() {
    let (arweave, log) = paged(Paging::StuckCursor).await;
    let report = verify_anchors(&arweave, &log, tenant(1), &[])
        .await
        .unwrap();
    assert_eq!(report.checked, 2, "the repeated page is not read again");
    assert_eq!(report.mismatched, [2]);
}

#[tokio::test]
async fn a_mismatch_found_before_a_gateway_error_still_fails() {
    let (arweave, log) = paged(Paging::FailsAfterFirstPage).await;
    let report = verify_anchors(&arweave, &log, tenant(1), &[8])
        .await
        .unwrap();
    assert_eq!(report.status(), AnchorStatus::Failed);
    assert_eq!(report.mismatched, [2]);
    assert_eq!(
        report.missing,
        Vec::<i64>::new(),
        "not concluded from a cut answer"
    );

    // Without a mismatch before the error, nothing is concluded.
    let inner = FakeArweave::default();
    let cps = [checkpoint(tenant(1), 2), checkpoint(tenant(1), 5)];
    for cp in &cps {
        anchor(&inner, cp).await;
    }
    let arweave = Paged {
        inner,
        paging: Paging::FailsAfterFirstPage,
    };
    let log = log_with(&cps).await;
    let report = verify_anchors(&arweave, &log, tenant(1), &[])
        .await
        .unwrap();
    assert_eq!(report, AnchorReport::unreachable());
}
