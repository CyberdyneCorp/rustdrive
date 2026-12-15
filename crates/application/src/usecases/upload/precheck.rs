//! What the protocol interfaces ask of the quotas before bytes move (quotas Q11, Q19): the
//! fast check of a declared length, and the room the caller has left for WebDAV's RFC 4331
//! properties. Both read the counters without locking anything; the commit decides.

use rustdrive_domain::SubjectId;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::{Counters, TenantUsage};
use crate::quota;
use crate::uow::Tx;
use crate::usecases::Services;

/// Refuses with `quota_exceeded`, before any byte is read, a write of `bytes` that does not fit
/// the tenant's limit or the caller's cap. Advisory: the commit checks again.
pub async fn precheck_write(
    s: &Services,
    ctx: &RequestContext,
    bytes: u64,
) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    let checked = quota::precheck(tx.as_mut(), ctx.tenant, &ctx.subject, bytes).await;
    tx.rollback().await?;
    checked
}

/// The scope that leaves the caller the least room: its used bytes and its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    /// The scope's stored bytes.
    pub used: u64,
    /// The scope's limit; `None` when nothing limits the caller (no limit, no cap, or a tenant
    /// whose counters were never reconciled, so nothing is refused).
    pub limit: Option<u64>,
}

impl Room {
    /// The bytes still free; `None` without a limit.
    pub fn available(&self) -> Option<u64> {
        self.limit.map(|l| l.saturating_sub(self.used))
    }
}

/// The caller's tighter scope: their cap when it leaves less room than the tenant's limit,
/// else the tenant's limit. Without any limit, the caller's own stored bytes and no limit.
pub async fn room(s: &Services, ctx: &RequestContext) -> Result<Room, AppError> {
    let mut tx = s.uow.begin().await?;
    let figures = read_figures(tx.as_mut(), ctx, &ctx.subject).await;
    tx.rollback().await?;
    let (tenant, user) = figures?;
    Ok(tighter(tenant.as_ref(), user.as_ref()))
}

async fn read_figures(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    subject: &SubjectId,
) -> Result<(Option<TenantUsage>, Option<Counters>), AppError> {
    let tenant = tx.usage().tenant(ctx.tenant).await?;
    let user = tx.usage().user(ctx.tenant, subject).await?;
    Ok((tenant, user))
}

/// [`room`] from the counters.
fn tighter(tenant: Option<&TenantUsage>, user: Option<&Counters>) -> Room {
    let own = Room {
        used: user.map_or(0, |u| u.logical),
        limit: None,
    };
    let Some(tenant) = tenant.filter(|t| t.enforced()) else {
        return own;
    };
    let scopes = [Some(&tenant.counters), user].into_iter().flatten();
    scopes
        .filter_map(|c| {
            c.limit.map(|limit| Room {
                used: c.logical,
                limit: Some(limit),
            })
        })
        .min_by_key(Room::available)
        .unwrap_or(own)
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{Level, Timestamp};

    use super::*;

    fn counters(logical: u64, limit: Option<u64>) -> Counters {
        Counters {
            logical,
            reserved: 0,
            limit,
            level: Level::NONE,
        }
    }

    fn tenant(logical: u64, limit: Option<u64>, reconciled: bool) -> TenantUsage {
        TenantUsage {
            counters: counters(logical, limit),
            peak: logical,
            plan: None,
            reconciled_at: reconciled.then(Timestamp::now_utc),
        }
    }

    #[test]
    fn the_cap_wins_when_it_leaves_less_room() {
        let t = tenant(50, Some(1000), true);
        let u = counters(4, Some(10));
        let room = tighter(Some(&t), Some(&u));
        assert_eq!(
            room,
            Room {
                used: 4,
                limit: Some(10)
            }
        );
        assert_eq!(room.available(), Some(6));
    }

    #[test]
    fn the_tenant_wins_when_it_leaves_less_room() {
        let t = tenant(995, Some(1000), true);
        let u = counters(4, Some(10));
        let room = tighter(Some(&t), Some(&u));
        assert_eq!(room.available(), Some(5));
        assert_eq!(room.used, 995);
    }

    #[test]
    fn no_limit_or_an_unreconciled_tenant_reports_own_bytes_only() {
        let u = counters(4, None);
        let none = Room {
            used: 4,
            limit: None,
        };
        assert_eq!(tighter(Some(&tenant(9, None, true)), Some(&u)), none);
        let capped = counters(4, Some(10));
        let unreconciled = tighter(Some(&tenant(9, Some(100), false)), Some(&capped));
        assert_eq!(unreconciled, none);
        assert_eq!(
            tighter(None, None),
            Room {
                used: 0,
                limit: None
            }
        );
    }
}
