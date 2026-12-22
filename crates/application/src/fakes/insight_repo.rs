//! `InsightRepo` over the fake state, with the keys and checks of migration 1600: both blobs
//! must be the tenant's, a document belongs to one record, and a ready record is never
//! replaced. The sweep's lists leave out tenants not `active` here.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    AiProvider, BlobId, ConsentState, Insight, InsightOutcome, InsightState, KekVersion, Node,
    TenantId, Timestamp,
};

use super::retention_repo::lineage;
use super::thumbnail_repo::{may_store_derived, owned_by};
use super::{FakeState, FakeTx};
use crate::error::AppError;
use crate::ports::InsightRepo;

type Key = (TenantId, BlobId);

#[derive(Debug, Clone, Default)]
pub struct InsightTable {
    pub rows: BTreeMap<Key, Insight>,
}

impl InsightTable {
    /// Whether a record names blob `id` of `tenant`, as its source or its document: the foreign
    /// keys that keep the blob's row.
    pub fn references(&self, tenant: TenantId, id: BlobId) -> bool {
        self.rows
            .values()
            .any(|i| i.tenant == tenant && (i.source == id || i.document() == Some(id)))
    }

    /// Whether `tenant` has any record.
    pub fn any_of(&self, tenant: TenantId) -> bool {
        self.rows.keys().any(|(t, _)| *t == tenant)
    }

    /// Another record that names `document`.
    fn named_elsewhere(&self, key: Key, document: BlobId) -> bool {
        self.rows
            .iter()
            .any(|(other, i)| *other != key && i.tenant == key.0 && i.document() == Some(document))
    }
}

/// Whether `outcome` carries a reason of its own state, as every CHECK of the table asks.
fn is_consistent(outcome: &InsightOutcome) -> bool {
    outcome
        .reason()
        .is_none_or(|reason| reason.state() == outcome.state())
}

/// What `PostgreSQL` refuses with a foreign key, a unique index or a CHECK.
fn check(state: &FakeState, insight: &Insight) -> Result<(), AppError> {
    let (tenant, blobs) = (insight.tenant, &state.blobs);
    let key = (tenant, insight.source);
    let document_ok = insight.document().is_none_or(|document| {
        document != insight.source
            && owned_by(blobs, tenant, document)
            && !insight.models.is_empty()
            && !state.insights.named_elsewhere(key, document)
    });
    let row_ok = insight.pipeline_version >= 1 && is_consistent(&insight.outcome);
    if owned_by(blobs, tenant, insight.source) && document_ok && row_ok {
        Ok(())
    } else {
        Err(AppError::internal(
            "ai_insights: a key or check refused the row",
        ))
    }
}

/// Whether `file` is neither quarantined nor below a confidential folder.
fn is_eligible(state: &FakeState, file: &Node) -> bool {
    let confidential = |id| {
        let node = state.tree.nodes.get(&id);
        node.is_some_and(|n| n.confidential)
    };
    !state.tree.quarantined.contains(&file.id)
        && !lineage(state, file.tenant, file.id)
            .into_iter()
            .any(confidential)
}

fn has_eligible_file(state: &FakeState, (tenant, source): Key) -> bool {
    let mut versions = state.versions.versions.values();
    versions.any(|v| {
        let file = state.tree.nodes.get(&v.node);
        v.tenant == tenant && v.blob == source && file.is_some_and(|f| is_eligible(state, f))
    })
}

fn retry_at(insight: &Insight) -> Option<Timestamp> {
    match insight.outcome {
        InsightOutcome::Waiting { retry_at, .. } => Some(retry_at),
        _ => None,
    }
}

#[async_trait]
impl InsightRepo for FakeTx {
    async fn find(
        &mut self,
        tenant: TenantId,
        source: BlobId,
    ) -> Result<Option<Insight>, AppError> {
        Ok(self.state().insights.rows.get(&(tenant, source)).cloned())
    }

    /// The fake has no row locks: a transaction holds the whole state.
    async fn lock_source(
        &mut self,
        tenant: TenantId,
        source: BlobId,
        kek: KekVersion,
    ) -> Result<bool, AppError> {
        Ok(may_store_derived(self.state(), tenant, source, kek))
    }

    /// A fake transaction runs alone, so there is nothing to lock.
    async fn lock_source_for_deletion(
        &mut self,
        _tenant: TenantId,
        _source: BlobId,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn record(&mut self, insight: &Insight) -> Result<bool, AppError> {
        let key = (insight.tenant, insight.source);
        let state = self.state();
        let existing = state.insights.rows.get(&key);
        if existing.is_some_and(|i| i.outcome.state() == InsightState::Ready) {
            return Ok(false);
        }
        check(state, insight)?;
        state.insights.rows.insert(key, insight.clone());
        Ok(true)
    }

    async fn drop_by_source(
        &mut self,
        tenant: TenantId,
        sources: &[BlobId],
    ) -> Result<Vec<Insight>, AppError> {
        let rows = &mut self.state().insights.rows;
        let dropped = sources.iter().filter_map(|s| rows.remove(&(tenant, *s)));
        Ok(dropped.collect())
    }

    async fn sources(
        &mut self,
        tenant: TenantId,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<BlobId>, AppError> {
        let keys = self.state().insights.rows.keys();
        Ok(keys
            .filter(|(t, source)| *t == tenant && after.is_none_or(|a| *source > a))
            .map(|(_, source)| *source)
            .take(usize::from(limit))
            .collect())
    }

    async fn waiting_due(
        &mut self,
        provider: &AiProvider,
        now: Timestamp,
        limit: u16,
    ) -> Result<Vec<Insight>, AppError> {
        let state = self.state();
        let consents = |tenant: TenantId| {
            let consent = state.ai_consent.get(&tenant);
            consent.is_some_and(|c| c.state(provider) == ConsentState::InForce)
        };
        let rows = state.insights.rows.values();
        let mut due: Vec<Insight> = rows
            .filter(|i| retry_at(i).is_some_and(|at| at <= now))
            .filter(|i| !state.residency.contains_key(&i.tenant) && consents(i.tenant))
            .cloned()
            .collect();
        due.sort_by_key(|i| (retry_at(i), i.tenant, i.source));
        due.truncate(usize::from(limit));
        Ok(due)
    }

    async fn count_waiting(&mut self) -> Result<u64, AppError> {
        let state = self.state();
        let rows = state.insights.rows.values();
        let waiting =
            rows.filter(|i| retry_at(i).is_some() && !state.residency.contains_key(&i.tenant));
        Ok(waiting.count() as u64)
    }

    async fn without_eligible_file(
        &mut self,
        after: Option<(TenantId, BlobId)>,
        limit: u16,
    ) -> Result<Vec<(TenantId, BlobId)>, AppError> {
        let state = &*self.state();
        let keys = state.insights.rows.keys().copied();
        Ok(keys
            .filter(|key| after.is_none_or(|a| *key > a))
            .filter(|(tenant, _)| !state.residency.contains_key(tenant))
            .filter(|key| !has_eligible_file(state, *key))
            .take(usize::from(limit))
            .collect())
    }
}
