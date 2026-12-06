//! The per-run limits (decision C15): a `ResourceLimiter` with `hooks.memory_bytes` for all the
//! linear memories of a run together, [`TABLE_ELEMENTS`] for all its tables together, and few
//! instances, memories and tables; the fuel of `hooks.fuel_per_run`; and the deadline at the
//! run's budget, enforced by the epoch callback while the component computes and by the host
//! calls' own timeouts while it waits for the caller.

use std::time::Instant;

use rustdrive_hooks_protocol::WireLimits;
use wasmtime::{ResourceLimiter, StoreContextMut, UpdateDeadline};

/// Most table elements of one run, over all its tables.
pub const TABLE_ELEMENTS: usize = 10_000;
/// Most instances in one store (a component instantiates several core instances).
pub const INSTANCES: usize = 10;
/// Most linear memories in one store (multi-memory is on, and each core instance may have one).
pub const MEMORIES: usize = 10;
/// Most tables in one store.
pub const TABLES: usize = 20;

/// The run's memories together grew past its limit. It traps, so the run is `limit_exceeded`
/// (a refused `memory.grow` would only make the guest's allocator abort with a plain trap).
#[derive(Debug, thiserror::Error)]
#[error("the component exceeded its memory limit of {limit} bytes")]
pub struct MemoryLimitExceeded {
    pub limit: usize,
}

/// The run's budget passed, while the component computed or waited on a host call.
#[derive(Debug, thiserror::Error)]
#[error("the component exceeded its time budget")]
pub struct DeadlineExceeded;

/// The memory, table and instance limits of one store. Sizes are summed over every memory and
/// table of the store, so a component cannot multiply its limit with more memories or more core
/// instances.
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

/// A growth past the memory's or table's own `maximum` fails in wasmtime anyway; it is refused
/// here so that it never counts toward the run's total.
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
        if beyond(desired, maximum) {
            return Ok(false);
        }
        let used = self
            .table_used
            .saturating_add(desired.saturating_sub(current));
        if used > TABLE_ELEMENTS {
            return Ok(false);
        }
        self.table_used = used;
        Ok(true)
    }

    fn instances(&self) -> usize {
        INSTANCES
    }

    fn memories(&self) -> usize {
        MEMORIES
    }

    fn tables(&self) -> usize {
        TABLES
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

    const PAGE: u64 = 64 * 1024;
    const P: usize = 64 * 1024;

    #[test]
    fn memory_is_limited_over_all_the_runs_memories() {
        let mut limiter = Limiter::new(3 * PAGE);
        assert!(limiter.memory_growing(0, 2 * P, None).unwrap());
        assert!(limiter.memory_growing(2 * P, 3 * P, None).unwrap());
        // A second memory starts from zero but counts toward the same total.
        let err = limiter.memory_growing(0, P, None).unwrap_err();
        assert!(err.is::<MemoryLimitExceeded>());
        // A growth past a memory's own maximum fails without counting.
        let mut limiter = Limiter::new(2 * PAGE);
        assert!(!limiter.memory_growing(0, 2 * P, Some(P)).unwrap());
        assert!(limiter.memory_growing(0, 2 * P, None).unwrap());
    }

    #[test]
    fn tables_are_limited_over_all_the_runs_tables() {
        let mut limiter = Limiter::new(0);
        assert!(limiter.table_growing(0, TABLE_ELEMENTS - 1, None).unwrap());
        assert!(!limiter.table_growing(0, 2, None).unwrap());
        assert!(limiter.table_growing(0, 1, None).unwrap());
        assert!(!limiter.table_growing(0, 1, None).unwrap());
        assert!(!Limiter::new(0).table_growing(0, 5, Some(4)).unwrap());
        assert_eq!(limiter.instances(), INSTANCES);
        assert_eq!(limiter.memories(), MEMORIES);
        assert_eq!(limiter.tables(), TABLES);
    }

    /// A core module with memories of `pages` pages; with `grow_last`, a start function grows
    /// the last memory by one page.
    fn module(pages: &[u64], grow_last: bool) -> Vec<u8> {
        use wasm_encoder::{
            CodeSection, Function, FunctionSection, Instruction, MemorySection, MemoryType, Module,
            StartSection, TypeSection,
        };
        let mut module = Module::new();
        if grow_last {
            let mut types = TypeSection::new();
            types.ty().function([], []);
            module.section(&types);
            let mut functions = FunctionSection::new();
            functions.function(0);
            module.section(&functions);
        }
        let mut memories = MemorySection::new();
        for &minimum in pages {
            memories.memory(MemoryType {
                minimum,
                maximum: None,
                memory64: false,
                shared: false,
                page_size_log2: None,
            });
        }
        module.section(&memories);
        if grow_last {
            module.section(&StartSection { function_index: 0 });
            let last = u32::try_from(pages.len() - 1).unwrap();
            let mut grow = Function::new([]);
            grow.instruction(&Instruction::I32Const(1))
                .instruction(&Instruction::MemoryGrow(last))
                .instruction(&Instruction::Drop)
                .instruction(&Instruction::End);
            let mut code = CodeSection::new();
            code.function(&grow);
            module.section(&code);
        }
        module.finish()
    }

    /// Instantiates `wasm` in a store of the hooks engine limited to `memory_bytes`.
    fn instantiate(wasm: &[u8], memory_bytes: u64) -> wasmtime::Result<()> {
        let engine = crate::engine::engine()?;
        let module = wasmtime::Module::new(&engine, wasm)?;
        let mut store = wasmtime::Store::new(&engine, Limiter::new(memory_bytes));
        store.limiter(|limiter| limiter);
        store.set_fuel(1_000_000)?;
        store.set_epoch_deadline(1_000_000);
        wasmtime::Instance::new(&mut store, &module, &[])?;
        Ok(())
    }

    #[test]
    fn two_memories_of_one_module_share_the_limit() {
        let two = module(&[2, 2], false);
        assert!(instantiate(&two, 4 * PAGE).is_ok());
        let err = instantiate(&two, 3 * PAGE).unwrap_err();
        assert!(err.is::<MemoryLimitExceeded>(), "{err:?}");
    }

    #[test]
    fn growing_a_second_memory_past_the_total_traps() {
        let grows = module(&[2, 1], true);
        assert!(instantiate(&grows, 4 * PAGE).is_ok());
        let err = instantiate(&grows, 3 * PAGE).unwrap_err();
        assert!(err.is::<MemoryLimitExceeded>(), "{err:?}");
    }

    #[test]
    fn a_store_refuses_more_memories_than_allowed() {
        assert!(instantiate(&module(&[0; MEMORIES], false), u64::MAX).is_ok());
        assert!(instantiate(&module(&[0; MEMORIES + 1], false), u64::MAX).is_err());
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
