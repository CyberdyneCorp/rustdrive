//! Storage usage for members and tenant admins (quotas Q15, Q17).
//!
//! | Use case | Needs | Reads or writes |
//! | --- | --- | --- |
//! | [`view`] | `rustdrive:read` | the tenant's figures and the caller's own, nothing about other users |
//! | [`admin_view`] | `drive.admin.quotas` + `rustdrive:admin` | [`view`] plus the plan's state |
//! | [`list_users`] | the same | every user with a usage row, with caps |
//! | [`set_cap`] | the same + `rustdrive:write` | a user's cap, audited `quota.cap_set`, levels |
//! | [`refresh_plan`] | the same | enqueues the tenant's plan sync, at most once a minute |
//! | [`snapshots`] | the same | the tenant's daily snapshots, without physical bytes |
//!
//! A denial is 403 and an `authz.denied` audit event naming the operation, as for every
//! permission check ([`access::require_permission_for`]).

#[cfg(test)]
mod tests;

use rustdrive_domain::{
    EventKind, JobId, Level, NewEvent, Permission, PlanName, PlanStatus, Rate, Scope, SubjectId,
    Timestamp,
};
use time::macros::format_description;
use time::{Date, Duration, UtcOffset};

use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::page::{Page, PageRequest};
use crate::ports::rate_limiter::RateKey;
use crate::ports::usage_reports::UserUsage;
use crate::ports::{Counters, DailyUsage, TenantUsage, UserSort};
use crate::quota::{self, Meter, plan_sync_job};
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// The longest snapshot range one request reads, in days (the default retention).
pub const MAX_SNAPSHOT_DAYS: i64 = 400;
/// The range read when the request names no start: 30 days up to the end.
pub const DEFAULT_SNAPSHOT_DAYS: i64 = 30;
/// Plan refreshes a tenant may ask for per minute.
const REFRESH_RATE: u32 = 1;

/// One scope's figures: stored and reserved bytes, its limit or cap, its level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Figures {
    pub used: u64,
    pub pending: u64,
    /// `None`: unlimited.
    pub limit: Option<u64>,
    pub level: Level,
}

impl From<&Counters> for Figures {
    fn from(c: &Counters) -> Self {
        Self {
            used: c.logical,
            pending: c.reserved,
            limit: c.limit,
            level: c.level,
        }
    }
}

/// `GET /v1/usage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageView {
    pub tenant: Figures,
    /// The tenant's plan; `None` before the first sync or without plans.
    pub plan: Option<PlanName>,
    /// The caller's figures; `limit` is their cap.
    pub caller: Figures,
    /// Whether a limit or cap applies now (counters reconciled, a limit set).
    pub enforced: bool,
    /// When the counters were last recomputed; `None`: never.
    pub reconciled_at: Option<Timestamp>,
}

/// `GET /v1/admin/usage`: [`UsageView`] and the plan's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminUsageView {
    pub usage: UsageView,
    pub plan_status: PlanStatus,
    pub entitlement_expires_at: Option<Timestamp>,
    pub synced_at: Option<Timestamp>,
    pub sync_error: Option<String>,
    pub override_bytes: Option<u64>,
    pub override_reason: Option<String>,
}

/// The tenant's and the caller's figures.
pub async fn view(s: &Services, ctx: &RequestContext) -> Result<UsageView, AppError> {
    ctx.require_scope(Scope::Read)?;
    let mut tx = s.uow.begin().await?;
    let usage = read_view(tx.as_mut(), ctx).await?;
    tx.rollback().await?;
    Ok(usage)
}

/// The usage view with the plan sync's state, for tenant admins.
pub async fn admin_view(s: &Services, ctx: &RequestContext) -> Result<AdminUsageView, AppError> {
    authorize(s, ctx, "usage.get").await?;
    let mut tx = s.uow.begin().await?;
    let usage = read_view(tx.as_mut(), ctx).await?;
    let quota = tx.quotas().get(ctx.tenant).await?;
    let sync = tx.usage_reports().plan_sync_state(ctx.tenant).await?;
    tx.rollback().await?;
    let sync = sync.unwrap_or_default();
    Ok(AdminUsageView {
        usage,
        plan_status: quota
            .as_ref()
            .map_or(PlanStatus::Fallback, |q| q.plan_status),
        entitlement_expires_at: sync.entitlement_expires_at,
        synced_at: quota.as_ref().and_then(|q| q.synced_at),
        sync_error: sync.sync_error,
        override_bytes: quota.as_ref().and_then(|q| q.override_bytes),
        override_reason: quota.and_then(|q| q.override_reason),
    })
}

/// One page of the tenant's users with their figures and caps, in `sort` order.
pub async fn list_users(
    s: &Services,
    ctx: &RequestContext,
    sort: UserSort,
    page: &PageRequest,
) -> Result<Page<UserUsage>, AppError> {
    authorize(s, ctx, "usage.list_users").await?;
    let mut tx = s.uow.begin().await?;
    let users = tx.usage_reports().users(ctx.tenant, sort, page).await?;
    tx.rollback().await?;
    Ok(users)
}

/// Sets (`Some`) or clears (`None`) `subject`'s storage cap, which may be below their usage.
/// Writes the audited `quota.cap_set` and recomputes the user's level (a lower cap may write
/// `quota.exceeded`) in one transaction. 422 `invalid_subject` for a subject that is not a user
/// of the tenant; nothing is stored then.
pub async fn set_cap(
    s: &Services,
    ctx: &RequestContext,
    subject: &SubjectId,
    cap: Option<u64>,
) -> Result<UserUsage, AppError> {
    authorize(s, ctx, "usage.set_cap").await?;
    ctx.require_scope(Scope::Write)?;
    if cap.is_some_and(|c| i64::try_from(c).is_err()) {
        return Err(AppError::invalid("the cap is too large"));
    }
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    if tx.members().find(ctx.tenant, subject).await?.is_none() {
        return Err(AppError::new(
            ErrorCode::InvalidSubject,
            "the subject is not a user of this organization",
        ));
    }
    let previous = tx.usage().user(ctx.tenant, subject).await?;
    tx.quotas()
        .set_cap(ctx.tenant, subject, cap, &ctx.subject, now)
        .await?;
    if cap.is_none() && previous.as_ref().is_some_and(|p| p.level != Level::NONE) {
        // Without a cap the user has no level; the change is the cap event's.
        tx.usage()
            .set_user_level(ctx.tenant, subject, Level::NONE)
            .await?;
    }
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::QuotaCapSet,
        Some(ctx.subject.clone()),
    )
    .field("subject", subject.as_str())
    .field("capBytes", cap)
    .field("previousCapBytes", previous.and_then(|p| p.limit))
    .audited();
    tx.events().append(&event).await?;
    let meter = Meter::new(&s.settings.quotas.levels, Some(&ctx.subject), now);
    quota::reevaluate(tx.as_mut(), meter, ctx.tenant, Some(subject)).await?;
    let user = user_figures(tx.as_mut(), ctx, subject).await?;
    tx.commit().await?;
    Ok(user)
}

/// Asks for the tenant's plan to be synced now: enqueues its `quotas.plan_sync_tenant` job
/// (one queued at a time). A second request within a minute enqueues nothing and succeeds.
pub async fn refresh_plan(s: &Services, ctx: &RequestContext) -> Result<(), AppError> {
    authorize(s, ctx, "usage.refresh_plan").await?;
    let key = RateKey::new("quota.refresh_plan", ctx.tenant.to_string());
    let rate = Rate::per_minute(REFRESH_RATE);
    if s.rate_limiter.acquire(&key, rate).await?.is_err() {
        return Ok(());
    }
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    let job = plan_sync_job(JobId::from_uuid(s.ids.next()), ctx.tenant, now);
    tx.jobs().enqueue(&job).await?;
    tx.commit().await
}

/// The tenant's daily snapshots of `from..=to` (defaults: the 30 days up to yesterday, UTC),
/// oldest first. 400 `invalid_request` when `from` is after `to` or the range is longer than
/// [`MAX_SNAPSHOT_DAYS`].
pub async fn snapshots(
    s: &Services,
    ctx: &RequestContext,
    from: Option<Date>,
    to: Option<Date>,
) -> Result<Vec<DailyUsage>, AppError> {
    authorize(s, ctx, "usage.snapshots").await?;
    let yesterday = s.clock.now().to_offset(UtcOffset::UTC).date() - Duration::days(1);
    let (from, to) = snapshot_range(from, to, yesterday)?;
    let mut tx = s.uow.begin().await?;
    let rows = tx.usage_reports().snapshots(ctx.tenant, from, to).await?;
    tx.rollback().await?;
    Ok(rows)
}

/// The days a snapshot request covers; see [`snapshots`].
pub fn snapshot_range(
    from: Option<Date>,
    to: Option<Date>,
    yesterday: Date,
) -> Result<(Date, Date), AppError> {
    let to = to.unwrap_or(yesterday);
    let from = from.unwrap_or_else(|| {
        to.checked_sub(Duration::days(DEFAULT_SNAPSHOT_DAYS - 1))
            .unwrap_or(to)
    });
    if from > to {
        return Err(AppError::invalid("`from` is after `to`"));
    }
    if (to - from).whole_days() >= MAX_SNAPSHOT_DAYS {
        return Err(AppError::invalid(format!(
            "a request covers at most {MAX_SNAPSHOT_DAYS} days"
        )));
    }
    Ok((from, to))
}

/// A `YYYY-MM-DD` day; 400 `invalid_request` otherwise.
pub fn parse_day(day: &str) -> Result<Date, AppError> {
    Date::parse(day, format_description!("[year]-[month]-[day]"))
        .map_err(|_| AppError::invalid(format!("`{day}` is not a YYYY-MM-DD day")))
}

/// `day` as `YYYY-MM-DD`.
pub fn format_day(day: Date) -> Result<String, AppError> {
    day.format(format_description!("[year]-[month]-[day]"))
        .map_err(|e| AppError::internal(format!("a day does not format: {e}")))
}

/// 403 without `drive.admin.quotas` or the admin scope, recording the denial as `operation`.
async fn authorize(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_permission_for(s, ctx, Permission::AdminQuotas, Some(operation)).await
}

async fn read_view(tx: &mut dyn Tx, ctx: &RequestContext) -> Result<UsageView, AppError> {
    let tenant = tx.usage().tenant(ctx.tenant).await?;
    let caller = tx.usage().user(ctx.tenant, &ctx.subject).await?;
    Ok(usage_view(tenant.as_ref(), caller.as_ref()))
}

/// The view of the tenant's counters and the caller's; a tenant without a counter row (created
/// before quotas) reads as empty and unenforced.
fn usage_view(tenant: Option<&TenantUsage>, caller: Option<&Counters>) -> UsageView {
    let figures = tenant
        .map(|t| Figures::from(&t.counters))
        .unwrap_or_default();
    let caller = caller.map(Figures::from).unwrap_or_default();
    let reconciled_at = tenant.and_then(|t| t.reconciled_at);
    let limited = figures.limit.is_some() || caller.limit.is_some();
    UsageView {
        tenant: figures,
        plan: tenant.and_then(|t| t.plan.clone()),
        caller,
        enforced: reconciled_at.is_some() && limited,
        reconciled_at,
    }
}

/// `subject`'s row as the users list shows it.
async fn user_figures(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    subject: &SubjectId,
) -> Result<UserUsage, AppError> {
    let counters = tx.usage().user(ctx.tenant, subject).await?;
    let figures = counters.as_ref().map(Figures::from).unwrap_or_default();
    Ok(UserUsage {
        subject: subject.clone(),
        logical: figures.used,
        reserved: figures.pending,
        cap: figures.limit,
        level: figures.level,
    })
}
