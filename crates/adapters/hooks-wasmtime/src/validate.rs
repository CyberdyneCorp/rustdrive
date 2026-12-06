//! Validation: whether a component implements a supported `rustdrive:hooks` world, and if
//! not, how it differs (the `mismatch` of 422 `invalid_component`). A component is valid when
//! wasmtime compiles it, it imports nothing from [`FORBIDDEN_PACKAGES`], every import is in the
//! linker (the `host` interface of `rustdrive:hooks@0.1` and the WASI subset) and it exports
//! `pre-commit` and `post-commit` with the world's signatures.

use rustdrive_domain::hook::{WIT_VERSION, WIT_WORLD};
use wasmtime::Engine;
use wasmtime::component::{Component, Linker};

use crate::bindings::UploadHookPre;
use crate::host::RunState;
use crate::wasi::FORBIDDEN_PACKAGES;

/// A compiled, linked component, ready to instantiate for a run.
pub type HookPre = UploadHookPre<RunState>;

/// Longest mismatch description.
pub const MAX_MISMATCH_BYTES: usize = 1024;

/// What a valid component implements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validated {
    pub world: String,
    pub version: String,
}

/// The world and version every valid component of this build implements.
pub fn supported() -> Validated {
    Validated {
        world: WIT_WORLD.to_owned(),
        version: WIT_VERSION.to_owned(),
    }
}

/// Compiles and links `wasm`, or describes why it is not a valid hook component.
pub fn compile(engine: &Engine, linker: &Linker<RunState>, wasm: &[u8]) -> Result<HookPre, String> {
    let component = Component::new(engine, wasm)
        .map_err(|e| mismatch(format!("not a WebAssembly component: {e:#}")))?;
    refuse_forbidden_imports(engine, &component)?;
    let instance = linker
        .instantiate_pre(&component)
        .map_err(|e| mismatch(format!("{e:#}")))?;
    UploadHookPre::new(instance).map_err(|e| mismatch(format!("{e:#}")))
}

fn refuse_forbidden_imports(engine: &Engine, component: &Component) -> Result<(), String> {
    let types = component.component_type();
    let forbidden: Vec<&str> = types
        .imports(engine)
        .map(|(name, _)| name)
        .filter(|name| FORBIDDEN_PACKAGES.iter().any(|p| name.starts_with(p)))
        .collect();
    if forbidden.is_empty() {
        return Ok(());
    }
    Err(mismatch(format!(
        "imports interfaces a hook may not use: {}",
        forbidden.join(", ")
    )))
}

/// `text` cut to [`MAX_MISMATCH_BYTES`] on a character boundary.
fn mismatch(text: String) -> String {
    cut(text, MAX_MISMATCH_BYTES)
}

/// `text` cut to at most `max` bytes on a character boundary.
pub(crate) fn cut(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_texts_are_cut_on_a_character_boundary() {
        assert_eq!(cut("héllo".into(), 2), "h");
        assert_eq!(cut("abc".into(), 10), "abc");
        assert_eq!(mismatch("x".repeat(5000)).len(), MAX_MISMATCH_BYTES);
        assert_eq!(supported().world, "upload-hook");
    }
}
