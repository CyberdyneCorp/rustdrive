//! The sandbox of the hooks role: the engine and its epoch ticker, the linker (the WASI subset
//! and the `host` interface), and the compiled-component cache. One per process.

use std::sync::Arc;

use bytes::Bytes;
use rustdrive_hooks_protocol::WireReport;
use sha2::{Digest, Sha256};
use wasmtime::Engine;
use wasmtime::component::{HasSelf, Linker};

use crate::bindings::UploadHook;
use crate::cache::CompiledCache;
use crate::host::RunState;
use crate::link::BoxLink;
use crate::run::{RunInput, execute};
use crate::validate::{HookPre, Validated, compile, supported};

/// Compiles, caches and runs components.
pub struct Runtime {
    engine: Engine,
    linker: Arc<Linker<RunState>>,
    cache: CompiledCache<Arc<HookPre>>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("cached", &self.cache.len())
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// A runtime caching at most `cache_entries` compiled components.
    pub fn new(cache_entries: usize) -> wasmtime::Result<Self> {
        let engine = crate::engine::engine()?;
        crate::engine::start_epoch_ticker(&engine)?;
        let mut linker = Linker::new(&engine);
        crate::wasi::add_to_linker(&mut linker)?;
        UploadHook::add_to_linker::<RunState, HasSelf<RunState>>(&mut linker, |state| state)?;
        Ok(Self {
            engine,
            linker: Arc::new(linker),
            cache: CompiledCache::new(cache_entries),
        })
    }

    /// Validates `wasm`; a valid component is also cached, so its first run needs no upload.
    pub async fn validate(&self, wasm: Bytes) -> Result<Validated, String> {
        let sha256 = sha256_hex(&wasm);
        self.load(&sha256, wasm).await?;
        Ok(supported())
    }

    /// The compiled component with this SHA-256, if cached.
    pub fn cached(&self, sha256: &str) -> Option<Arc<HookPre>> {
        self.cache.get(sha256)
    }

    /// Compiles `wasm`, whose SHA-256 the caller checked, and caches it.
    pub async fn load(&self, sha256: &str, wasm: Bytes) -> Result<Arc<HookPre>, String> {
        let engine = self.engine.clone();
        let linker = self.linker.clone();
        // Compiling is CPU-bound: keep it off the connection tasks' threads.
        let compiled = tokio::task::spawn_blocking(move || compile(&engine, &linker, &wasm))
            .await
            .map_err(|e| format!("compiling the component failed: {e}"))??;
        let compiled = Arc::new(compiled);
        self.cache.insert(sha256, compiled.clone());
        Ok(compiled)
    }

    /// Runs `pre` over `link`.
    pub async fn run(
        &self,
        pre: &HookPre,
        link: BoxLink,
        input: RunInput,
    ) -> (WireReport, BoxLink) {
        execute(&self.engine, pre, link, input).await
    }

    /// How many compiled components are cached.
    pub fn cached_count(&self) -> usize {
        self.cache.len()
    }
}

/// Lower-case hex SHA-256 of `data`, the cache key.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Whether `text` is a lower-case hex SHA-256.
pub fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_are_lower_case_hex() {
        let sha = sha256_hex(b"abc");
        assert_eq!(
            sha,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(is_sha256(&sha));
        assert!(!is_sha256(&sha.to_uppercase()));
        assert!(!is_sha256("abc"));
    }

    #[tokio::test]
    async fn bytes_that_are_not_a_component_are_invalid_and_not_cached() {
        let runtime = Runtime::new(4).unwrap();
        let core = Bytes::from_static(&[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
        let mismatch = runtime.validate(core).await.unwrap_err();
        assert!(
            mismatch.contains("not a WebAssembly component"),
            "{mismatch}"
        );
        assert!(runtime.validate(Bytes::new()).await.is_err());
        assert_eq!(runtime.cached_count(), 0);
    }
}
