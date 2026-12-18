//! The limits of one render (design TH5): the file's size and pixels (judged before decoding),
//! the instance's memory (the file included), the deadline, and optional fuel.

use std::time::{Duration, Instant};

use wasmtime::{ResourceLimiter, StoreContextMut, UpdateDeadline};

/// The `thumbnails.*` limits the renderer applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbnailLimits {
    /// Larger files are refused as `too_large` without being read.
    pub max_source_bytes: u64,
    /// Pictures with more pixels are refused as `too_large` from their header.
    pub max_pixels: u64,
    /// The instance's linear memory, the copy of the file included.
    pub memory_bytes: u64,
    /// Time per render, from instantiation to the module's answer.
    pub timeout: Duration,
    /// Instructions per render; `None` leaves only the deadline (and avoids metering's cost).
    pub fuel: Option<u64>,
}

impl Default for ThumbnailLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 64 * 1024 * 1024,
            max_pixels: 50_000_000,
            memory_bytes: 256 * 1024 * 1024,
            timeout: Duration::from_secs(10),
            fuel: None,
        }
    }
}

/// Most table elements of one instance.
pub const TABLE_ELEMENTS: usize = 10_000;

/// The instance's memory grew past its limit: the render ends as `memory`.
#[derive(Debug, thiserror::Error)]
#[error("the decoder exceeded its memory limit of {limit} bytes")]
pub struct MemoryLimitExceeded {
    pub limit: usize,
}

/// The render's deadline passed: it ends as `timeout`.
#[derive(Debug, thiserror::Error)]
#[error("the decoder exceeded its time limit")]
pub struct DeadlineExceeded;

/// The memory and table limits of one store, which holds one instance with one memory.
#[derive(Debug, Clone, Copy)]
pub struct Limiter {
    memory_bytes: usize,
    memory_used: usize,
    table_used: usize,
}

impl Limiter {
    pub fn new(memory_bytes: u64) -> Self {
        Self {
            memory_bytes: usize::try_from(memory_bytes).unwrap_or(usize::MAX),
            memory_used: 0,
            table_used: 0,
        }
    }
}

fn beyond(desired: usize, maximum: Option<usize>) -> bool {
    maximum.is_some_and(|max| desired > max)
}

impl ResourceLimiter for Limiter {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if beyond(desired, maximum) {
            return Ok(false);
        }
        let used = self
            .memory_used
            .saturating_add(desired.saturating_sub(current));
        // A trap, not a refused growth: the guest's allocator would abort with a plain trap,
        // and the render would read as a crash instead of `memory`.
        if used > self.memory_bytes {
            return Err(MemoryLimitExceeded {
                limit: self.memory_bytes,
            }
            .into());
        }
        self.memory_used = used;
        Ok(true)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let used = self
            .table_used
            .saturating_add(desired.saturating_sub(current));
        if beyond(desired, maximum) || used > TABLE_ELEMENTS {
            return Ok(false);
        }
        self.table_used = used;
        Ok(true)
    }

    fn instances(&self) -> usize {
        1
    }

    fn memories(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        1
    }
}

/// The epoch callback of a render ending at `deadline`: it continues tick by tick until the
/// deadline, then traps with [`DeadlineExceeded`].
pub fn on_epoch<T>(
    deadline: Instant,
) -> impl FnMut(StoreContextMut<'_, T>) -> wasmtime::Result<UpdateDeadline> + Send + Sync + 'static
{
    move |_| {
        if Instant::now() >= deadline {
            Err(DeadlineExceeded.into())
        } else {
            Ok(UpdateDeadline::Continue(1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: usize = 64 * 1024;

    #[test]
    fn memory_growth_past_the_limit_traps() {
        let mut limiter = Limiter::new(3 * 64 * 1024);
        assert!(limiter.memory_growing(0, 2 * P, None).unwrap());
        assert!(limiter.memory_growing(2 * P, 3 * P, None).unwrap());
        let err = limiter.memory_growing(3 * P, 4 * P, None).unwrap_err();
        assert!(err.is::<MemoryLimitExceeded>());
        assert!(
            !Limiter::new(u64::MAX)
                .memory_growing(0, 2 * P, Some(P))
                .unwrap()
        );
    }

    #[test]
    fn tables_and_instances_are_bounded() {
        let mut limiter = Limiter::new(0);
        assert!(limiter.table_growing(0, TABLE_ELEMENTS, None).unwrap());
        assert!(
            !limiter
                .table_growing(TABLE_ELEMENTS, TABLE_ELEMENTS + 1, None)
                .unwrap()
        );
        assert!(!Limiter::new(0).table_growing(0, 5, Some(4)).unwrap());
        assert_eq!(
            (limiter.instances(), limiter.memories(), limiter.tables()),
            (1, 1, 1)
        );
    }

    #[test]
    fn the_defaults_are_the_designs() {
        let limits = ThumbnailLimits::default();
        assert_eq!(limits.max_source_bytes, 64 << 20);
        assert_eq!(limits.max_pixels, 50_000_000);
        assert_eq!(limits.memory_bytes, 256 << 20);
        assert_eq!(limits.timeout, Duration::from_secs(10));
        assert_eq!(limits.fuel, None);
    }
}
