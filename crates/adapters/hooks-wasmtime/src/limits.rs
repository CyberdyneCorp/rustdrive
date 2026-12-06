//! The per-run limits (decision C15): a `ResourceLimiter` with `hooks.memory_bytes` per linear
//! memory, 10,000 table elements and 10 instances; the fuel of `hooks.fuel_per_run`; and the
//! deadline at the run's budget, enforced by the epoch callback while the component computes
//! and by the host calls' own timeouts while it waits for the caller.

use std::time::Instant;

use rustdrive_hooks_protocol::WireLimits;
use wasmtime::{ResourceLimiter, StoreContextMut, UpdateDeadline};

/// Most elements of one table.
pub const TABLE_ELEMENTS: usize = 10_000;
/// Most instances in one store (a component instantiates several core instances).
pub const INSTANCES: usize = 10;

/// A memory grew past the run's limit. It traps, so the run is `limit_exceeded` (a refused
/// `memory.grow` would only make the guest's allocator abort with a plain trap).
#[derive(Debug, thiserror::Error)]
#[error("the component exceeded its memory limit of {limit} bytes")]
pub struct MemoryLimitExceeded {
    pub limit: usize,
}

/// The run's budget passed, while the component computed or waited on a host call.
#[derive(Debug, thiserror::Error)]
#[error("the component exceeded its time budget")]
pub struct DeadlineExceeded;

/// The memory, table and instance limits of one store.
#[derive(Debug, Clone, Copy)]
pub struct Limiter {
    memory_bytes: usize,
}

impl Limiter {
    pub fn new(memory_bytes: u64) -> Self {
        Self {
            memory_bytes: usize::try_from(memory_bytes).unwrap_or(usize::MAX),
        }
    }
}

impl ResourceLimiter for Limiter {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory_bytes {
            return Err(MemoryLimitExceeded {
                limit: self.memory_bytes,
            }
            .into());
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(desired <= TABLE_ELEMENTS)
    }

    fn instances(&self) -> usize {
        INSTANCES
    }
}

/// `requested`, each limit lowered to the hooks role's own `ceiling`: the caller chooses the
/// limits of a run, within the role's settings.
pub fn clamp(requested: WireLimits, ceiling: WireLimits) -> WireLimits {
    WireLimits {
        fuel: requested.fuel.min(ceiling.fuel),
        memory_bytes: requested.memory_bytes.min(ceiling.memory_bytes),
        budget_ms: requested.budget_ms.min(ceiling.budget_ms),
        max_read_bytes: requested.max_read_bytes.min(ceiling.max_read_bytes),
    }
}

/// The epoch callback of a run ending at `deadline`: at every tick the component yields to the
/// executor (so a busy run never holds a thread) until the deadline, then traps with
/// [`DeadlineExceeded`].
pub fn on_epoch<T>(
    deadline: Instant,
) -> impl FnMut(StoreContextMut<'_, T>) -> wasmtime::Result<UpdateDeadline> + Send + Sync + 'static
{
    move |_| {
        if Instant::now() >= deadline {
            Err(DeadlineExceeded.into())
        } else {
            Ok(UpdateDeadline::Yield(1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_beyond_the_limit_traps_and_tables_are_bounded() {
        let mut limiter = Limiter::new(1024);
        assert!(limiter.memory_growing(0, 1024, None).unwrap());
        let err = limiter.memory_growing(1024, 1025, None).unwrap_err();
        assert!(err.is::<MemoryLimitExceeded>());
        assert!(limiter.table_growing(0, TABLE_ELEMENTS, None).unwrap());
        assert!(!limiter.table_growing(0, TABLE_ELEMENTS + 1, None).unwrap());
        assert_eq!(limiter.instances(), INSTANCES);
    }

    #[test]
    fn the_caller_chooses_limits_within_the_ceiling() {
        let ceiling = WireLimits {
            fuel: 100,
            memory_bytes: 100,
            budget_ms: 100,
            max_read_bytes: 100,
        };
        let asked = WireLimits {
            fuel: 50,
            memory_bytes: 500,
            budget_ms: 100,
            max_read_bytes: 0,
        };
        let granted = clamp(asked, ceiling);
        assert_eq!(
            granted,
            WireLimits {
                fuel: 50,
                memory_bytes: 100,
                budget_ms: 100,
                max_read_bytes: 0,
            }
        );
    }
}
