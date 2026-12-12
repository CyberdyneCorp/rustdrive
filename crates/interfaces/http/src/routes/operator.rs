//! `/v1/operator/*`: the read-only operator API (tui-console K11–K14). Every handler takes
//! [`RequireOperator`] first, so nothing about the query is looked at before the caller is
//! authorized. Mounted only with `operator.enabled` (404 otherwise); the OpenAPI document
//! always describes it.

use rustdrive_api_types::operator as dto;
use rustdrive_application::AppError;
use rustdrive_application::operator::{self, types};
use rustdrive_application::ports::operator_catalog::{MoveListing, PlacementFilter, RouteCounts};
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::tenant_moves::MoveId;
use rustdrive_domain::OrgId;
use rustdrive_domain::shard::{PlacementState, ShardId};

use super::prelude::*;
use crate::auth::operator::RequireOperator;
use crate::conventions::{PageTokens, QueryBinding};

/// Page size when `pageSize` is absent.
const DEFAULT_PAGE_SIZE: u16 = 100;
/// The largest `pageSize`.
const MAX_PAGE_SIZE: u16 = 500;
/// `top` when absent.
const DEFAULT_TOP: u16 = 20;

/// The installation at a glance: shards, tenants, moves, and cross-shard totals.
#[utoipa::path(
    get,
    path = "/v1/operator/overview",
    tag = "operator",
    operation_id = "getOperatorOverview",
    responses(
        (status = 200, description = "The overview", body = dto::OperatorOverview),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_overview(
    caller: RequireOperator,
) -> ApiResult<Json<dto::OperatorOverview>> {
    let o = operator::overview(&caller.services, &caller.op).await?;
    Ok(Json(dto::OperatorOverview {
        generated_at: o.generated_at,
        shards: dto::ShardCounts {
            active: o.shards.active,
            draining: o.shards.draining,
            retired: o.shards.retired,
            ready: o.shards.ready,
            unready: o.shards.unready,
        },
        tenants: dto::TenantCounts {
            provisioning: o.tenants.provisioning,
            active: o.tenants.active,
            moving: o.tenants.moving,
        },
        moves: dto::MoveCounts {
            unfinished: o.moves.unfinished,
            by_step: o
                .moves
                .by_step
                .into_iter()
                .map(|(step, n)| (step.as_str().to_owned(), n))
                .collect(),
        },
        jobs: dto::JobTotals {
            queued: o.jobs.queued,
            running: o.jobs.running,
            dead: o.jobs.dead,
            oldest_due_seconds: o.jobs.oldest_due_seconds,
        },
        audit: dto::AuditTotals {
            failed: o.audit.failed,
            never_verified: o.audit.never_verified,
        },
        usage: dto::UsageTotals {
            bytes: o.usage.bytes,
            blobs: o.usage.blobs,
            quota_bytes: o.usage.quota_bytes,
        },
        node: dto::NodeFigures {
            version: o.node.version,
            roles: o.node.roles,
            started_at: o.node.started_at,
            upload_bytes: o.node.upload_bytes,
            download_bytes: o.node.download_bytes,
        },
        shards_failed: failed(o.shards_failed),
    }))
}

/// Every registered shard with its tenant count and this node's readiness of it.
#[utoipa::path(
    get,
    path = "/v1/operator/shards",
    tag = "operator",
    operation_id = "listOperatorShards",
    responses(
        (status = 200, description = "The shards", body = dto::OperatorShardList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_shards(
    caller: RequireOperator,
) -> ApiResult<Json<dto::OperatorShardList>> {
    let list = operator::shards(&caller.services, &caller.op).await?;
    Ok(Json(dto::OperatorShardList {
        generated_at: list.generated_at,
        shards: list
            .shards
            .into_iter()
            .map(|s| dto::OperatorShard {
                id: s.id.as_str().to_owned(),
                state: s.state.as_str().to_owned(),
                accepts_tenants: s.accepts_tenants,
                weight: s.weight,
                tenants: s.tenants,
                ready: s.ready,
                reason: s.reason,
            })
            .collect(),
    }))
}

/// One page of placements with each tenant's storage and routing-key counts.
#[utoipa::path(
    get,
    path = "/v1/operator/tenants",
    tag = "operator",
    operation_id = "listOperatorTenants",
    params(dto::OperatorTenantsQuery),
    responses(
        (status = 200, description = "One page of tenants", body = dto::OperatorTenantPage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_tenants(
    caller: RequireOperator,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<dto::OperatorTenantsQuery>,
) -> ApiResult<Json<dto::OperatorTenantPage>> {
    let filter = PlacementFilter {
        shard: query.shard.as_deref().map(parse_shard).transpose()?,
        state: query.state.as_deref().map(parse_state).transpose()?,
    };
    let binding = QueryBinding::new("operator.tenants.list")
        .param("shard", query.shard.as_deref().unwrap_or(""))
        .param("state", query.state.as_deref().unwrap_or(""));
    let paging = Paging::new(&caller, tokens, binding, query.page_size, query.page_token)?;
    let page = operator::tenants(&caller.services, &caller.op, &filter, &paging.request).await?;
    Ok(Json(dto::OperatorTenantPage {
        generated_at: page.generated_at,
        tenants: page.tenants.into_iter().map(tenant_dto).collect(),
        next_page_token: paging.sign(page.next.as_ref())?,
        shards_failed: failed(page.shards_failed),
    }))
}

/// One organization's placement with its storage, audit state and moves.
#[utoipa::path(
    get,
    path = "/v1/operator/tenants/{orgId}",
    tag = "operator",
    operation_id = "getOperatorTenant",
    params(("orgId" = String, Path, description = "The organization ID")),
    responses(
        (status = 200, description = "The tenant", body = dto::OperatorTenantDetail),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_tenant(
    caller: RequireOperator,
    ApiPath(org): ApiPath<String>,
) -> ApiResult<Json<dto::OperatorTenantDetail>> {
    let t = operator::tenant(&caller.services, &caller.op, &OrgId::new(org)).await?;
    let (bytes, blobs, quota_bytes) = size_fields(t.size);
    Ok(Json(dto::OperatorTenantDetail {
        generated_at: t.generated_at,
        tenant_id: t.tenant.as_uuid(),
        org_id: t.org.as_str().to_owned(),
        short_id: t.short_id,
        shard: t.shard.as_str().to_owned(),
        epoch: t.epoch.0,
        state: t.state.as_str().to_owned(),
        bytes,
        blobs,
        quota_bytes,
        audit: t.audit.map(|a| dto::OperatorAuditState {
            head_seq: a.head_seq,
            verified_seq: a.verified_seq,
            verified_at: a.verified_at,
            status: a.status,
            failed_seq: a.failed_seq,
        }),
        moves: t.moves.into_iter().map(move_dto).collect(),
        shards_failed: failed(t.shards_failed),
    }))
}

/// One page of tenant moves, newest first.
#[utoipa::path(
    get,
    path = "/v1/operator/moves",
    tag = "operator",
    operation_id = "listOperatorMoves",
    params(dto::OperatorMovesQuery),
    responses(
        (status = 200, description = "One page of moves", body = dto::OperatorMovePage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_moves(
    caller: RequireOperator,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<dto::OperatorMovesQuery>,
) -> ApiResult<Json<dto::OperatorMovePage>> {
    let listing = parse_listing(query.state.as_deref())?;
    let binding = QueryBinding::new("operator.moves.list").param("state", listing.as_str());
    let paging = Paging::new(&caller, tokens, binding, query.page_size, query.page_token)?;
    let page = operator::moves(&caller.services, &caller.op, listing, &paging.request).await?;
    Ok(Json(dto::OperatorMovePage {
        generated_at: page.generated_at,
        moves: page.moves.into_iter().map(move_dto).collect(),
        next_page_token: paging.sign(page.next.as_ref())?,
    }))
}

/// One move with a summary of its verification.
#[utoipa::path(
    get,
    path = "/v1/operator/moves/{moveId}",
    tag = "operator",
    operation_id = "getOperatorMove",
    params(("moveId" = Uuid, Path)),
    responses(
        (status = 200, description = "The move", body = dto::OperatorMoveDetail),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_move(
    caller: RequireOperator,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<dto::OperatorMoveDetail>> {
    let m = operator::move_detail(&caller.services, &caller.op, MoveId(id)).await?;
    Ok(Json(dto::OperatorMoveDetail {
        generated_at: m.generated_at,
        tenant_move: move_dto(m.view),
        fenced_at: m.fenced_at,
        force: m.force,
        lease_held: m.lease_held,
        started_by: m.started_by,
        verification: m.verification.map(|v| dto::VerificationSummary {
            tables_checked: v.tables_checked,
            tables_differing: v.tables_differing,
        }),
        sync_restarts: m.sync_restarts,
        pass1_chunks: m.pass1_chunks,
    }))
}

/// Storage per shard and the largest tenants across shards.
#[utoipa::path(
    get,
    path = "/v1/operator/usage",
    tag = "operator",
    operation_id = "getOperatorUsage",
    params(dto::OperatorUsageQuery),
    responses(
        (status = 200, description = "Storage use", body = dto::OperatorUsage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_usage(
    caller: RequireOperator,
    ApiQuery(query): ApiQuery<dto::OperatorUsageQuery>,
) -> ApiResult<Json<dto::OperatorUsage>> {
    let top = query.top.unwrap_or(DEFAULT_TOP);
    if !(1..=operator::MAX_TOP).contains(&top) {
        return Err(
            AppError::invalid(format!("top is between 1 and {}", operator::MAX_TOP)).into(),
        );
    }
    let u = operator::usage(&caller.services, &caller.op, top).await?;
    Ok(Json(dto::OperatorUsage {
        generated_at: u.generated_at,
        shards: u
            .shards
            .into_iter()
            .map(|s| dto::ShardUsage {
                shard: s.shard.as_str().to_owned(),
                bytes: s.bytes,
                blobs: s.blobs,
                tenants: s.tenants,
            })
            .collect(),
        top: u
            .top
            .into_iter()
            .map(|t| dto::TopTenant {
                tenant_id: t.tenant.as_uuid(),
                org_id: t.org.as_str().to_owned(),
                shard: t.shard.as_str().to_owned(),
                bytes: t.bytes,
                blobs: t.blobs,
                quota_bytes: t.quota_bytes,
            })
            .collect(),
        shards_failed: failed(u.shards_failed),
    }))
}

/// The job backlog per shard and kind.
#[utoipa::path(
    get,
    path = "/v1/operator/jobs",
    tag = "operator",
    operation_id = "getOperatorJobs",
    responses(
        (status = 200, description = "The job backlog", body = dto::OperatorJobs),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_jobs(caller: RequireOperator) -> ApiResult<Json<dto::OperatorJobs>> {
    let j = operator::jobs(&caller.services, &caller.op).await?;
    Ok(Json(dto::OperatorJobs {
        generated_at: j.generated_at,
        rows: j
            .rows
            .into_iter()
            .map(|r| dto::ShardJobs {
                shard: r.shard.as_str().to_owned(),
                kind: r.kind,
                queued: r.queued,
                running: r.running,
                dead: r.dead,
                oldest_due_seconds: r.oldest_due_seconds,
            })
            .collect(),
        shards_failed: failed(j.shards_failed),
    }))
}

/// A list request's page: its size and position, and the signer of the next token, bound to
/// the caller's tenant and the query.
struct Paging {
    request: PageRequest,
    tokens: PageTokens,
    binding: QueryBinding,
    tenant: rustdrive_domain::TenantId,
    now: rustdrive_domain::Timestamp,
}

impl Paging {
    fn new(
        caller: &RequireOperator,
        tokens: PageTokens,
        binding: QueryBinding,
        size: Option<u16>,
        token: Option<String>,
    ) -> Result<Self, ApiError> {
        let size = size.unwrap_or(DEFAULT_PAGE_SIZE);
        if !(1..=MAX_PAGE_SIZE).contains(&size) {
            return Err(
                AppError::invalid(format!("pageSize is between 1 and {MAX_PAGE_SIZE}")).into(),
            );
        }
        let (tenant, now) = (caller.tenant, caller.services.clock.now());
        let after = tokens.verify_opt(tenant, &binding, token.as_deref(), now)?;
        let request = match after {
            Some(cursor) => PageRequest::after(cursor, size),
            None => PageRequest::first(size),
        };
        Ok(Self {
            request,
            tokens,
            binding,
            tenant,
            now,
        })
    }

    fn sign(
        &self,
        next: Option<&rustdrive_application::ports::page::PageCursor>,
    ) -> Result<Option<String>, ApiError> {
        next.map(|c| self.tokens.sign(self.tenant, &self.binding, c, self.now))
            .transpose()
            .map_err(ApiError::from)
    }
}

fn parse_shard(value: &str) -> Result<ShardId, ApiError> {
    ShardId::parse(value).map_err(|_| AppError::invalid("shard is not a shard ID").into())
}

fn parse_state(value: &str) -> Result<PlacementState, ApiError> {
    PlacementState::parse(value)
        .ok_or_else(|| AppError::invalid("state is one of provisioning, active, moving").into())
}

fn parse_listing(value: Option<&str>) -> Result<MoveListing, ApiError> {
    match value {
        None | Some("unfinished") => Ok(MoveListing::Unfinished),
        Some("finished") => Ok(MoveListing::Finished),
        Some("all") => Ok(MoveListing::All),
        Some(_) => Err(AppError::invalid("state is one of unfinished, finished, all").into()),
    }
}

fn failed(failures: Vec<types::ShardFailed>) -> Vec<dto::ShardFailed> {
    failures
        .into_iter()
        .map(|f| dto::ShardFailed {
            shard: f.shard.as_str().to_owned(),
            reason: f.reason,
        })
        .collect()
}

fn size_fields(size: Option<types::TenantSize>) -> (Option<u64>, Option<u64>, Option<u64>) {
    match size {
        Some(s) => (Some(s.bytes), Some(s.blobs), s.quota_bytes),
        None => (None, None, None),
    }
}

fn routing_keys(r: RouteCounts) -> dto::RoutingKeyCounts {
    dto::RoutingKeyCounts {
        share_link: r.share_link,
        file_request: r.file_request,
        access_key: r.access_key,
        site_slug: r.site_slug,
    }
}

fn tenant_dto(t: types::TenantRow) -> dto::OperatorTenant {
    let (bytes, blobs, quota_bytes) = size_fields(t.size);
    dto::OperatorTenant {
        tenant_id: t.tenant.as_uuid(),
        org_id: t.org.as_str().to_owned(),
        shard: t.shard.as_str().to_owned(),
        epoch: t.epoch.0,
        state: t.state.as_str().to_owned(),
        bytes,
        blobs,
        quota_bytes,
        routing_keys: routing_keys(t.routes),
    }
}

fn move_dto(m: types::MoveView) -> dto::OperatorMove {
    dto::OperatorMove {
        id: m.id.0,
        tenant_id: m.tenant.as_uuid(),
        org_id: m.org.map(|o| o.as_str().to_owned()),
        from: m.from.as_str().to_owned(),
        to: m.to.as_str().to_owned(),
        mode: m.mode.as_str().to_owned(),
        verify_mode: m.verify_mode.as_str().to_owned(),
        step: m.step.as_str().to_owned(),
        steps: m.steps.iter().map(|s| s.as_str().to_owned()).collect(),
        step_index: m.step_index.and_then(|i| u32::try_from(i).ok()),
        started_at: m.started_at,
        step_started_at: m.step_started_at,
        finished_at: m.finished_at,
        fence_attempts: m.fence_attempts,
        estimate_seconds: m.estimate_seconds,
        abort_requested: m.abort_requested,
        error: m.error,
    }
}
