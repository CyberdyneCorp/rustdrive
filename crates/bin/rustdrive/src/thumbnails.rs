//! The thumbnail decoder of this build (thumbnails design TH4). The image and CI embed it
//! (`RUSTDRIVE_THUMBNAIL_MODULE` at build time); a plain `cargo build` does not, and a worker
//! of such a build says at startup that thumbnails are off.

use std::fmt;

use crate::roles::{Role, RoleSet};

/// Whether this build can make thumbnails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decoder {
    /// No module was embedded: thumbnails are off whatever the settings say.
    Missing,
    /// A module of this many bytes is embedded.
    Embedded(usize),
}

impl Decoder {
    pub fn of(module: Option<&[u8]>) -> Self {
        module.map_or(Self::Missing, |wasm| Self::Embedded(wasm.len()))
    }

    /// This build's decoder.
    pub fn of_build() -> Self {
        Self::of(rustdrive_thumbnails_wasmtime::embedded_module())
    }
}

impl fmt::Display for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(
                f,
                "thumbnails are off: this build embeds no thumbnail decoder (build with {})",
                rustdrive_thumbnails_wasmtime::MODULE_ENV
            ),
            Self::Embedded(bytes) => write!(f, "thumbnail decoder embedded ({bytes} bytes)"),
        }
    }
}

/// The startup line of a node with the worker role, which makes thumbnails: a warning when
/// they are off for want of a module.
pub fn log_startup(roles: &RoleSet) {
    if !roles.contains(Role::Worker) {
        return;
    }
    match Decoder::of_build() {
        decoder @ Decoder::Missing => warn_off(decoder),
        decoder @ Decoder::Embedded(_) => announce(decoder),
    }
}

fn warn_off(decoder: Decoder) {
    tracing::warn!(role = "worker", "{decoder}");
}

fn announce(decoder: Decoder) {
    tracing::info!(role = "worker", "{decoder}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_without_a_module_says_thumbnails_are_off() {
        let line = Decoder::of(None).to_string();
        assert!(line.starts_with("thumbnails are off"), "{line}");
        assert!(line.contains("RUSTDRIVE_THUMBNAIL_MODULE"), "{line}");
        assert_eq!(
            Decoder::of(Some(b"\0asm")).to_string(),
            "thumbnail decoder embedded (4 bytes)"
        );
    }

    #[test]
    fn this_build_reports_what_it_embeds() {
        let expected = rustdrive_thumbnails_wasmtime::embedded_module().map(<[u8]>::len);
        let reported = match Decoder::of_build() {
            Decoder::Missing => None,
            Decoder::Embedded(bytes) => Some(bytes),
        };
        assert_eq!(reported, expected);
    }
}
