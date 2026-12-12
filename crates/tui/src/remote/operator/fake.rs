//! The operator area of [`FakeRemote`]: its data lives in [`FakeOperator`] (the fake's
//! `operator` field), and each call is recorded as `Call::Operator(OperatorCall::..)` through
//! `FakeRemote::begin`, so tests can inject failures and check that no operator request was
//! sent.
//!
//! Like the server, it pages tenants and moves with an opaque token, leaves the sizes of a
//! tenant on a shard that did not answer out (`None`, never zero), and answers 404 to every call
//! while the operator API is off, which it is until data is set ([`FakeRemote::operator_on`]).
//! While it is on, a report that was not set answers empty, as an empty install's server does;
//! only an unknown organization or move ID answers 404 then.

use std::collections::BTreeMap;

use async_trait::async_trait;
use uuid::Uuid;

use super::OperatorRemote;
use super::types::{
    AuditCounts, AuditState, JobBacklog, JobCounts, MoveCounts, MoveDetail, MoveFilter, MovePage,
    MoveQuery, NodeFigures, Overview, ShardCounts, ShardFailed, ShardList, Tenant, TenantCounts,
    TenantDetail, TenantPage, TenantQuery, Usage, UsageReport,
};
use crate::remote::fake::{Call, FakeRemote};
use crate::remote::{RemoteError, RemoteResult};

pub use super::demo::demo_overview;

/// The most moves a tenant's detail lists, as the server does.
const TENANT_MOVES: usize = 20;

/// The operator data the fake serves.
#[derive(Debug, Default)]
pub struct FakeOperator {
    /// `false`: the operator API is off, and every call answers 404.
    on: bool,
    overview: Option<Overview>,
    shards: Option<ShardList>,
    tenants: Vec<Tenant>,
    /// Audit states by organization.
    audits: BTreeMap<String, AuditState>,
    /// Newest first.
    moves: Vec<MoveDetail>,
    usage: Option<UsageReport>,
    jobs: Option<JobBacklog>,
    /// The shards the fan-outs cannot reach.
    failed: Vec<ShardFailed>,
    /// The largest page it answers, whatever the screen asks for.
    page_cap: Option<u16>,
}

/// One operator call the screens made.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OperatorCall {
    Overview,
    Shards,
    Tenants(TenantQuery),
    Tenant(String),
    Moves(MoveQuery),
    Move(Uuid),
    Usage,
    Jobs,
}

/// Everything the operator fake answers; `demo.rs` builds the demo install's.
#[derive(Debug, Clone, Default)]
pub struct Install {
    pub overview: Option<Overview>,
    pub shards: Option<ShardList>,
    pub tenants: Vec<Tenant>,
    pub audits: BTreeMap<String, AuditState>,
    pub moves: Vec<MoveDetail>,
    pub usage: Option<UsageReport>,
    pub jobs: Option<JobBacklog>,
    pub failed: Vec<ShardFailed>,
}

impl FakeRemote {
    /// Serves `install` with the operator API on.
    pub fn operator_on(&self, install: Install) {
        let operator = &mut self.lock().operator;
        operator.on = true;
        operator.overview = install.overview;
        operator.shards = install.shards;
        operator.tenants = install.tenants;
        operator.audits = install.audits;
        operator.moves = install.moves;
        operator.usage = install.usage;
        operator.jobs = install.jobs;
        operator.failed = install.failed;
    }

    /// Turns the operator API off: every operator call answers 404, as a server without
    /// `operator.enabled` does.
    pub fn operator_off(&self) {
        self.lock().operator.on = false;
    }

    /// Serves `overview` from `GET /v1/operator/overview`, with the operator API on.
    pub fn set_overview(&self, overview: Overview) {
        let operator = &mut self.lock().operator;
        operator.on = true;
        operator.overview = Some(overview);
    }

    /// Answers at most `size` tenants or moves a page, so a test can page through a few.
    pub fn cap_operator_pages(&self, size: u16) {
        self.lock().operator.page_cap = Some(size);
    }

    /// Makes `shard` one the fan-outs cannot reach, for `reason`.
    pub fn fail_shard(&self, shard: &str, reason: &str) {
        self.lock().operator.failed.push(ShardFailed {
            shard: shard.into(),
            reason: reason.into(),
        });
    }
}

/// Fills `fake` with the demo install (`rustdrive tui --demo`).
pub(crate) fn demo(fake: &FakeRemote) {
    fake.operator_on(super::demo::install());
}

impl FakeOperator {
    /// The data, or 404 while the operator API is off.
    fn served(&self) -> RemoteResult<&Self> {
        if self.on {
            Ok(self)
        } else {
            Err(RemoteError::NotFound)
        }
    }

    fn reachable(&self, shard: &str) -> bool {
        !self.failed.iter().any(|f| f.shard == shard)
    }

    /// `tenant` as the server shows it: no sizes when its shard did not answer.
    fn sized(&self, tenant: &Tenant) -> Tenant {
        if self.reachable(&tenant.shard) {
            return tenant.clone();
        }
        Tenant {
            bytes: None,
            blobs: None,
            quota_bytes: None,
            ..tenant.clone()
        }
    }

    fn page_size(&self, asked: u16) -> usize {
        usize::from(self.page_cap.map_or(asked, |cap| cap.min(asked)).max(1))
    }

    fn tenant_page(&self, query: &TenantQuery) -> RemoteResult<TenantPage> {
        let wanted = |t: &&Tenant| {
            query.shard.as_ref().is_none_or(|s| *s == t.shard)
                && query.state.as_ref().is_none_or(|s| *s == t.state)
        };
        let rows: Vec<Tenant> = self.tenants.iter().filter(wanted).cloned().collect();
        let size = self.page_size(query.page_size);
        let (rows, next_page_token) = page(&rows, query.page_token.as_deref(), size)?;
        Ok(TenantPage {
            generated_at: super::demo::generated_at(),
            tenants: rows.iter().map(|t| self.sized(t)).collect(),
            next_page_token,
            shards_failed: self.failed.clone(),
        })
    }

    fn tenant_detail(&self, org_id: &str) -> RemoteResult<TenantDetail> {
        let tenant = self.tenants.iter().find(|t| t.org_id == org_id);
        let tenant = self.sized(tenant.ok_or(RemoteError::NotFound)?);
        let reachable = self.reachable(&tenant.shard);
        let moves = self.moves.iter().map(|m| &m.tenant_move);
        let moves = moves.filter(|m| m.tenant_id == tenant.tenant_id);
        Ok(TenantDetail {
            generated_at: super::demo::generated_at(),
            tenant_id: tenant.tenant_id,
            short_id: tenant.tenant_id.simple().to_string()[..12].to_owned(),
            org_id: tenant.org_id,
            shard: tenant.shard,
            epoch: tenant.epoch,
            state: tenant.state,
            bytes: tenant.bytes,
            blobs: tenant.blobs,
            quota_bytes: tenant.quota_bytes,
            audit: self.audits.get(org_id).cloned().filter(|_| reachable),
            moves: moves.take(TENANT_MOVES).cloned().collect(),
            shards_failed: self.failed.clone(),
        })
    }

    fn move_page(&self, query: &MoveQuery) -> RemoteResult<MovePage> {
        let wanted = |m: &&MoveDetail| match query.filter {
            MoveFilter::All => true,
            MoveFilter::Unfinished => m.tenant_move.finished_at.is_none(),
            MoveFilter::Finished => m.tenant_move.finished_at.is_some(),
        };
        let rows: Vec<_> = self.moves.iter().filter(wanted).collect();
        let size = self.page_size(query.page_size);
        let (rows, next_page_token) = page(&rows, query.page_token.as_deref(), size)?;
        Ok(MovePage {
            generated_at: super::demo::generated_at(),
            moves: rows.iter().map(|m| m.tenant_move.clone()).collect(),
            next_page_token,
        })
    }
}

/// One page of `rows` from the offset `token` names (`o<offset>`), and the next page's token.
fn page<T: Clone>(
    rows: &[T],
    token: Option<&str>,
    size: usize,
) -> RemoteResult<(Vec<T>, Option<String>)> {
    let offset = match token {
        None => 0,
        Some(token) => token
            .strip_prefix('o')
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| RemoteError::Rejected {
                status: 400,
                message: "invalid page token".into(),
            })?,
    };
    let end = (offset + size).min(rows.len());
    let next = (end < rows.len()).then(|| format!("o{end}"));
    Ok((rows.get(offset..end).unwrap_or_default().to_vec(), next))
}

/// The overview of an install with nothing set: all zero, as an empty install's server answers.
fn empty_overview() -> Overview {
    let generated_at = super::demo::generated_at();
    Overview {
        generated_at,
        shards: ShardCounts::default(),
        tenants: TenantCounts::default(),
        moves: MoveCounts::default(),
        jobs: JobCounts::default(),
        audit: AuditCounts::default(),
        usage: Usage::default(),
        node: NodeFigures {
            version: String::new(),
            roles: Vec::new(),
            started_at: generated_at,
            upload_bytes: 0,
            download_bytes: 0,
        },
        shards_failed: Vec::new(),
    }
}

/// `Some(answer)`, else 404.
fn found<T: Clone>(answer: Option<&T>) -> RemoteResult<T> {
    answer.cloned().ok_or(RemoteError::NotFound)
}

#[async_trait]
impl OperatorRemote for FakeRemote {
    async fn overview(&self) -> RemoteResult<Overview> {
        let inner = self.begin(Call::Operator(OperatorCall::Overview))?;
        let overview = inner.operator.served()?.overview.clone();
        Ok(overview.unwrap_or_else(empty_overview))
    }

    async fn shards(&self) -> RemoteResult<ShardList> {
        let inner = self.begin(Call::Operator(OperatorCall::Shards))?;
        let shards = inner.operator.served()?.shards.clone();
        Ok(shards.unwrap_or_else(|| ShardList {
            generated_at: super::demo::generated_at(),
            shards: Vec::new(),
        }))
    }

    async fn tenants(&self, query: &TenantQuery) -> RemoteResult<TenantPage> {
        let inner = self.begin(Call::Operator(OperatorCall::Tenants(query.clone())))?;
        inner.operator.served()?.tenant_page(query)
    }

    async fn tenant(&self, org_id: &str) -> RemoteResult<TenantDetail> {
        let inner = self.begin(Call::Operator(OperatorCall::Tenant(org_id.into())))?;
        inner.operator.served()?.tenant_detail(org_id)
    }

    async fn moves(&self, query: &MoveQuery) -> RemoteResult<MovePage> {
        let inner = self.begin(Call::Operator(OperatorCall::Moves(query.clone())))?;
        inner.operator.served()?.move_page(query)
    }

    async fn move_detail(&self, id: Uuid) -> RemoteResult<MoveDetail> {
        let inner = self.begin(Call::Operator(OperatorCall::Move(id)))?;
        let moves = &inner.operator.served()?.moves;
        found(moves.iter().find(|m| m.tenant_move.id == id))
    }

    async fn install_usage(&self, top: u16) -> RemoteResult<UsageReport> {
        let inner = self.begin(Call::Operator(OperatorCall::Usage))?;
        let usage = inner.operator.served()?.usage.clone();
        let mut usage = usage.unwrap_or_else(|| UsageReport {
            generated_at: super::demo::generated_at(),
            shards: Vec::new(),
            top: Vec::new(),
            shards_failed: Vec::new(),
        });
        usage.top.truncate(usize::from(top));
        Ok(usage)
    }

    async fn job_backlog(&self) -> RemoteResult<JobBacklog> {
        let inner = self.begin(Call::Operator(OperatorCall::Jobs))?;
        let jobs = inner.operator.served()?.jobs.clone();
        Ok(jobs.unwrap_or_else(|| JobBacklog {
            generated_at: super::demo::generated_at(),
            rows: Vec::new(),
            shards_failed: Vec::new(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(token: Option<&str>) -> TenantQuery {
        TenantQuery {
            shard: None,
            state: None,
            page_size: 15,
            page_token: token.map(Into::into),
        }
    }

    #[tokio::test]
    async fn every_call_is_a_404_while_the_api_is_off() {
        let fake = FakeRemote::default();
        assert_eq!(fake.overview().await, Err(RemoteError::NotFound));
        assert_eq!(fake.shards().await, Err(RemoteError::NotFound));
        assert_eq!(fake.tenants(&query(None)).await, Err(RemoteError::NotFound));
        fake.operator_on(Install::default());
        fake.operator_off();
        assert_eq!(fake.job_backlog().await, Err(RemoteError::NotFound));
    }

    #[tokio::test]
    async fn unset_reports_answer_empty_while_the_api_is_on() {
        let fake = FakeRemote::default();
        fake.set_overview(demo_overview());
        assert_eq!(fake.shards().await.unwrap().shards, []);
        assert_eq!(fake.job_backlog().await.unwrap().rows, []);
        assert_eq!(fake.install_usage(5).await.unwrap().shards, []);
        assert_eq!(fake.tenants(&query(None)).await.unwrap().tenants, []);
        fake.operator_on(Install::default());
        assert_eq!(fake.overview().await.unwrap().tenants.active, 0);
        assert_eq!(fake.tenant("org-nope").await, Err(RemoteError::NotFound));
    }

    #[tokio::test]
    async fn tenants_page_with_a_token_and_filter() {
        let fake = FakeRemote::demo();
        let first = fake.tenants(&query(None)).await.unwrap();
        assert_eq!(first.tenants.len(), 15);
        let token = first.next_page_token.clone();
        let second = fake.tenants(&query(token.as_deref())).await.unwrap();
        let third = fake
            .tenants(&query(second.next_page_token.as_deref()))
            .await
            .unwrap();
        assert_eq!((second.tenants.len(), third.tenants.len()), (15, 10));
        assert_eq!(third.next_page_token, None);
        let s2 = TenantQuery {
            shard: Some("s2".into()),
            ..query(None)
        };
        let page = fake.tenants(&s2).await.unwrap();
        assert!(page.tenants.iter().all(|t| t.shard == "s2"), "{page:?}");
        let bad = fake.tenants(&query(Some("x"))).await;
        assert!(matches!(
            bad,
            Err(RemoteError::Rejected { status: 400, .. })
        ));
    }

    #[tokio::test]
    async fn a_tenant_on_a_failed_shard_has_no_sizes_and_no_audit_state() {
        let fake = FakeRemote::demo();
        let on_s3 = fake
            .lock()
            .operator
            .tenants
            .iter()
            .find(|t| t.shard == "s3")
            .cloned();
        let on_s3 = on_s3.unwrap();
        let detail = fake.tenant(&on_s3.org_id).await.unwrap();
        assert_eq!(
            (detail.bytes, detail.blobs, detail.audit),
            (None, None, None)
        );
        assert_eq!(detail.shards_failed[0].shard, "s3");
        assert_eq!(fake.tenant("org-nope").await, Err(RemoteError::NotFound));
    }

    #[tokio::test]
    async fn moves_filter_by_state_and_their_details_resolve() {
        let fake = FakeRemote::demo();
        let page = |filter| MoveQuery {
            filter,
            page_size: 100,
            page_token: None,
        };
        let unfinished = fake.moves(&page(MoveFilter::Unfinished)).await.unwrap();
        assert_eq!(unfinished.moves.len(), 1);
        assert_eq!(unfinished.moves[0].step, "catching_up");
        let all = fake.moves(&page(MoveFilter::All)).await.unwrap();
        assert_eq!(all.moves.len(), 3);
        let detail = fake.move_detail(all.moves[0].id).await.unwrap();
        assert_eq!(detail.tenant_move, all.moves[0]);
        assert_eq!(
            fake.move_detail(Uuid::nil()).await,
            Err(RemoteError::NotFound)
        );
    }

    #[tokio::test]
    async fn calls_are_recorded_and_can_fail() {
        let fake = FakeRemote::demo();
        let unavailable = RemoteError::Unavailable { retry_after: None };
        fake.fail(Call::Operator(OperatorCall::Usage), unavailable.clone());
        assert_eq!(fake.install_usage(5).await, Err(unavailable));
        fake.recover(&Call::Operator(OperatorCall::Usage));
        assert_eq!(fake.install_usage(5).await.unwrap().top.len(), 5);
        assert_eq!(
            fake.calls(),
            [
                Call::Operator(OperatorCall::Usage),
                Call::Operator(OperatorCall::Usage)
            ]
        );
    }
}
