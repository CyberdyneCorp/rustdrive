//! Thumbnails of untrusted pictures (thumbnails design TH4, TH5): the `ThumbnailRenderer`
//! adapter. The decoders are `guest/`, a core WebAssembly module with no imports that
//! `build.rs` embeds; this crate runs it in wasmtime, a fresh instance per file, with a memory
//! cap, a deadline and optionally fuel, streams the file into the instance and checks what
//! comes back before anyone trusts it.
//!
//! Modules:
//! - [`engine`]: the wasmtime `Engine` and its epoch ticker.
//! - [`limits`]: [`ThumbnailLimits`], the memory limiter and the deadline.
//! - [`output`]: the check of the module's JPEG.
//! - [`run`]: one file on one fresh instance.
//! - [`renderer`]: [`WasmThumbnailRenderer`], the port's implementation.

pub mod engine;
pub mod limits;
pub mod output;
pub mod renderer;
pub mod run;

pub use limits::ThumbnailLimits;
pub use renderer::{LoadError, WasmThumbnailRenderer};

/// The build-time variable naming the module to embed (`build.rs`).
pub const MODULE_ENV: &str = "RUSTDRIVE_THUMBNAIL_MODULE";

#[cfg(thumbnail_module)]
const EMBEDDED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/thumbnailer.wasm"));

/// The decoder module this build embeds; `None` for a build without [`MODULE_ENV`], which
/// runs with thumbnails off.
pub fn embedded_module() -> Option<&'static [u8]> {
    #[cfg(thumbnail_module)]
    {
        Some(EMBEDDED)
    }
    #[cfg(not(thumbnail_module))]
    {
        None
    }
}
