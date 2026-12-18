//! One file on one fresh instance: instantiate and reserve room for the file
//! ([`Run::start`]), stream the bytes into the instance's memory ([`Run::write`]), then ask for
//! the thumbnail and check it ([`Run::render`]). The store, and with it every byte the module
//! saw, is dropped at the end, so nothing carries over from one file to the next.

use std::time::{Duration, Instant};

use bytes::Bytes;
use rustdrive_application::error::AppError;
use rustdrive_application::ports::RenderedThumbnail;
use rustdrive_domain::ThumbnailReason;
use wasmtime::{Engine, Instance, Memory, Module, Store, Trap, TypedFunc};

use crate::limits::{DeadlineExceeded, Limiter, MemoryLimitExceeded, ThumbnailLimits, on_epoch};
use crate::output::{MAX_OUTPUT_BYTES, checked_dimensions};

/// Why a render stopped before a thumbnail: the file's fault, or not.
#[derive(Debug)]
pub enum Stop {
    Refused(ThumbnailReason),
    Failed(AppError),
}

impl From<ThumbnailReason> for Stop {
    fn from(reason: ThumbnailReason) -> Self {
        Self::Refused(reason)
    }
}

impl From<AppError> for Stop {
    fn from(err: AppError) -> Self {
        Self::Failed(err)
    }
}

/// The module's exports (`guest/src/abi.rs`).
#[derive(Clone)]
pub struct Exports {
    pub memory: Memory,
    pub version: TypedFunc<(), u32>,
    alloc: TypedFunc<u32, u32>,
    render: TypedFunc<(u32, u64), u32>,
    output_ptr: TypedFunc<(), u32>,
    output_len: TypedFunc<(), u32>,
}

impl std::fmt::Debug for Exports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Exports").finish_non_exhaustive()
    }
}

impl Exports {
    /// The exports of `instance`, with their types checked.
    pub fn bind(store: &mut Store<Limiter>, instance: &Instance) -> wasmtime::Result<Self> {
        Ok(Self {
            memory: instance
                .get_memory(&mut *store, "memory")
                .ok_or_else(|| wasmtime::format_err!("the module exports no `memory`"))?,
            version: instance.get_typed_func(&mut *store, "thumb_version")?,
            alloc: instance.get_typed_func(&mut *store, "thumb_alloc")?,
            render: instance.get_typed_func(&mut *store, "thumb_render")?,
            output_ptr: instance.get_typed_func(&mut *store, "thumb_output_ptr")?,
            output_len: instance.get_typed_func(&mut *store, "thumb_output_len")?,
        })
    }
}

/// The reason a call into the module that failed with `err` gives.
pub fn classify(err: &wasmtime::Error) -> ThumbnailReason {
    if err.is::<MemoryLimitExceeded>() {
        ThumbnailReason::Memory
    } else if err.is::<DeadlineExceeded>()
        || matches!(
            err.downcast_ref::<Trap>(),
            Some(Trap::OutOfFuel | Trap::Interrupt)
        )
    {
        ThumbnailReason::Timeout
    } else {
        ThumbnailReason::Crashed
    }
}

fn trapped(err: &wasmtime::Error) -> Stop {
    Stop::Refused(classify(err))
}

/// A fresh store whose deadline is `timeout` from now.
pub fn store(engine: &Engine, limits: &ThumbnailLimits) -> wasmtime::Result<Store<Limiter>> {
    let mut store = Store::new(engine, Limiter::new(limits.memory_bytes));
    store.limiter(|limiter| limiter);
    if let Some(fuel) = limits.fuel {
        store.set_fuel(fuel)?;
    }
    arm(&mut store, limits.timeout);
    Ok(store)
}

fn arm(store: &mut Store<Limiter>, timeout: Duration) {
    store.set_epoch_deadline(1);
    store.epoch_deadline_callback(on_epoch(Instant::now() + timeout));
}

/// A file being rendered.
#[derive(Debug)]
pub struct Run {
    store: Store<Limiter>,
    exports: Exports,
    input: u32,
    len: u32,
    written: u32,
    limits: ThumbnailLimits,
}

impl Run {
    /// A fresh instance of `module` with room for `len` bytes. Blocks: run it off the async
    /// threads.
    pub fn start(
        engine: &Engine,
        module: &Module,
        limits: ThumbnailLimits,
        len: u32,
    ) -> Result<Self, Stop> {
        let mut store = store(engine, &limits)
            .map_err(|err| Stop::Failed(AppError::internal(err.to_string())))?;
        let instance = Instance::new(&mut store, module, &[]).map_err(|err| trapped(&err))?;
        let exports = Exports::bind(&mut store, &instance).map_err(|_| ThumbnailReason::Crashed)?;
        let input = exports
            .alloc
            .call(&mut store, len)
            .map_err(|err| trapped(&err))?;
        Ok(Self {
            store,
            exports,
            input,
            len,
            written: 0,
            limits,
        })
    }

    /// Appends `chunk` to the file in the instance. More bytes than announced is an error, not
    /// a refusal: storage, not the file, is wrong.
    pub fn write(&mut self, chunk: &[u8]) -> Result<(), Stop> {
        let end = u32::try_from(chunk.len())
            .ok()
            .and_then(|n| self.written.checked_add(n))
            .filter(|&end| end <= self.len)
            .ok_or_else(|| AppError::internal("the stream is longer than the content's size"))?;
        let at = usize::try_from(u64::from(self.input) + u64::from(self.written))
            .map_err(|_| ThumbnailReason::Crashed)?;
        // The module chose `input`; a place outside its memory is its fault.
        self.exports
            .memory
            .write(&mut self.store, at, chunk)
            .map_err(|_| ThumbnailReason::Crashed)?;
        self.written = end;
        Ok(())
    }

    /// The size of the instance's memory: what the render used at most, since a WebAssembly
    /// memory never shrinks.
    pub fn memory_bytes(&self) -> usize {
        self.exports.memory.data_size(&self.store)
    }

    /// Renders the file to at most `max_side` pixels and checks the answer. Blocks: run it off
    /// the async threads.
    pub fn render(&mut self, max_side: u32) -> Result<RenderedThumbnail, Stop> {
        if self.written != self.len {
            return Err(AppError::internal("the stream is shorter than the content's size").into());
        }
        arm(&mut self.store, self.limits.timeout);
        let args = (max_side, self.limits.max_pixels);
        let code = self
            .exports
            .render
            .call(&mut self.store, args)
            .map_err(|err| trapped(&err))?;
        match code {
            0 => self.output(max_side),
            1 => Err(ThumbnailReason::Unsupported.into()),
            2 => Err(ThumbnailReason::Damaged.into()),
            3 => Err(ThumbnailReason::TooLarge.into()),
            _ => Err(ThumbnailReason::Crashed.into()),
        }
    }

    fn output(&mut self, max_side: u32) -> Result<RenderedThumbnail, Stop> {
        let crashed = |_| Stop::Refused(ThumbnailReason::Crashed);
        let ptr = self
            .exports
            .output_ptr
            .call(&mut self.store, ())
            .map_err(|err| trapped(&err))?;
        let len = self
            .exports
            .output_len
            .call(&mut self.store, ())
            .map_err(|err| trapped(&err))?;
        let start = usize::try_from(ptr).map_err(crashed)?;
        let len = usize::try_from(len).map_err(crashed)?;
        if len > MAX_OUTPUT_BYTES {
            return Err(ThumbnailReason::Crashed.into());
        }
        let jpeg = self
            .exports
            .memory
            .data(&self.store)
            .get(start..start.saturating_add(len))
            .ok_or(ThumbnailReason::Crashed)?;
        let (width, height) = checked_dimensions(jpeg, max_side).ok_or(ThumbnailReason::Crashed)?;
        let side = |v: u32| u16::try_from(v).map_err(|_| Stop::from(ThumbnailReason::Crashed));
        Ok(RenderedThumbnail {
            jpeg: Bytes::copy_from_slice(jpeg),
            width: side(width)?,
            height: side(height)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traps_map_to_reasons() {
        let cases: [(wasmtime::Error, ThumbnailReason); 5] = [
            (
                MemoryLimitExceeded { limit: 1 }.into(),
                ThumbnailReason::Memory,
            ),
            (DeadlineExceeded.into(), ThumbnailReason::Timeout),
            (Trap::OutOfFuel.into(), ThumbnailReason::Timeout),
            (Trap::Interrupt.into(), ThumbnailReason::Timeout),
            (
                Trap::UnreachableCodeReached.into(),
                ThumbnailReason::Crashed,
            ),
        ];
        for (err, reason) in cases {
            assert_eq!(classify(&err), reason, "{err}");
        }
    }
}
