//! [`WasmThumbnailRenderer`]: the `ThumbnailRenderer` port on the embedded decoder module.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use rustdrive_application::error::AppError;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::{RenderedThumbnail, Rendering, ThumbnailRenderer};
use rustdrive_domain::{ThumbnailReason, ThumbnailSize};
use wasmtime::{Engine, Module};

use crate::limits::ThumbnailLimits;
use crate::run::{Exports, Run, Stop, store};

/// How long past its deadline a render may take to stop. The epoch callback stops the module
/// at the deadline; this bounds only the unexpected.
const GRACE: Duration = Duration::from_secs(1);

/// Why a module cannot be the decoder.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("the thumbnail module does not compile: {0}")]
    Compile(String),
    /// The module would reach the host: it must import nothing.
    #[error("the thumbnail module imports `{0}`; it must import nothing")]
    Import(String),
    #[error("the thumbnail module does not have the expected exports: {0}")]
    Exports(String),
    #[error("the thumbnail ticker cannot start: {0}")]
    Ticker(#[from] std::io::Error),
}

struct Inner {
    wasm: Arc<[u8]>,
    engine: Engine,
    module: Module,
    version: u32,
    limits: ThumbnailLimits,
}

/// Renders thumbnails with a decoder module that imports nothing, a fresh instance per file.
#[derive(Clone)]
pub struct WasmThumbnailRenderer {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for WasmThumbnailRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmThumbnailRenderer")
            .field("version", &self.inner.version)
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

impl WasmThumbnailRenderer {
    /// Compiles `wasm` and checks it: no import, the exports of `guest/src/abi.rs`.
    pub fn new(wasm: &[u8], limits: ThumbnailLimits) -> Result<Self, LoadError> {
        let engine = crate::engine::engine(limits.fuel.is_some())
            .map_err(|err| LoadError::Compile(err.to_string()))?;
        let module =
            Module::new(&engine, wasm).map_err(|err| LoadError::Compile(err.to_string()))?;
        if let Some(import) = module.imports().next() {
            return Err(LoadError::Import(format!(
                "{}::{}",
                import.module(),
                import.name()
            )));
        }
        let version = version(&engine, &module, &limits)?;
        crate::engine::start_epoch_ticker(&engine)?;
        Ok(Self {
            inner: Arc::new(Inner {
                wasm: wasm.into(),
                engine,
                module,
                version,
                limits,
            }),
        })
    }

    /// The renderer of the module this build embeds, or `None` for a build without one.
    pub fn embedded(limits: ThumbnailLimits) -> Result<Option<Self>, LoadError> {
        crate::embedded_module()
            .map(|wasm| Self::new(wasm, limits))
            .transpose()
    }

    pub fn limits(&self) -> ThumbnailLimits {
        self.inner.limits
    }

    /// The same module under other limits, without compiling it again unless fuel metering
    /// is switched on or off (which needs another engine).
    pub fn with_limits(&self, limits: ThumbnailLimits) -> Result<Self, LoadError> {
        if limits.fuel.is_some() != self.inner.limits.fuel.is_some() {
            return Self::new(&self.inner.wasm, limits);
        }
        Ok(Self {
            inner: Arc::new(Inner {
                wasm: self.inner.wasm.clone(),
                engine: self.inner.engine.clone(),
                module: self.inner.module.clone(),
                version: self.inner.version,
                limits,
            }),
        })
    }

    async fn rendered(
        &self,
        source: ByteStream,
        len: u64,
        max_side: u32,
    ) -> Result<RenderedThumbnail, Stop> {
        let limits = self.inner.limits;
        if len > limits.max_source_bytes {
            return Err(ThumbnailReason::TooLarge.into());
        }
        let len32 = u32::try_from(len).map_err(|_| ThumbnailReason::TooLarge)?;
        let inner = self.inner.clone();
        let mut run =
            blocking(move || Run::start(&inner.engine, &inner.module, inner.limits, len32)).await?;
        copy(&mut run, source).await?;
        let finish = blocking(move || run.render(max_side));
        tokio::time::timeout(limits.timeout + GRACE, finish)
            .await
            .unwrap_or(Err(ThumbnailReason::Timeout.into()))
    }
}

/// The module's version, from an instance of its own; a module that cannot answer is refused.
fn version(engine: &Engine, module: &Module, limits: &ThumbnailLimits) -> Result<u32, LoadError> {
    let failed = |err: wasmtime::Error| LoadError::Exports(err.to_string());
    let mut store = store(engine, limits).map_err(failed)?;
    let instance = wasmtime::Instance::new(&mut store, module, &[]).map_err(failed)?;
    let exports = Exports::bind(&mut store, &instance).map_err(failed)?;
    exports.version.call(&mut store, ()).map_err(failed)
}

async fn copy(run: &mut Run, mut source: ByteStream) -> Result<(), Stop> {
    while let Some(chunk) = source.next().await {
        let chunk = chunk.map_err(AppError::from)?;
        run.write(&chunk)?;
    }
    Ok(())
}

/// Runs `f` on the blocking pool: compiling, instantiating and decoding are CPU-bound.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, Stop> + Send + 'static,
) -> Result<T, Stop> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|err| Stop::Failed(AppError::internal(err.to_string())))?
}

#[async_trait]
impl ThumbnailRenderer for WasmThumbnailRenderer {
    fn decoder_version(&self) -> u32 {
        self.inner.version
    }

    async fn render(
        &self,
        source: ByteStream,
        len: u64,
        size: ThumbnailSize,
    ) -> Result<Rendering, AppError> {
        match self.rendered(source, len, u32::from(size.get())).await {
            Ok(thumbnail) => Ok(Rendering::Ready(thumbnail)),
            Err(Stop::Refused(reason)) => Ok(Rendering::Refused(reason)),
            Err(Stop::Failed(err)) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_the_problem() {
        assert!(
            LoadError::Import("env::f".into())
                .to_string()
                .contains("env::f")
        );
    }
}
