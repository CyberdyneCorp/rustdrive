//! The thumbnail decoder of this build (thumbnails design TH4). The image and CI embed it
//! (`RUSTDRIVE_THUMBNAIL_MODULE` at build time); a plain `cargo build` does not, and a worker
//! of such a build says at startup that thumbnails are off.
//!
//! The module is compiled once per process ([`renderer`]); the API asks for its version too
//! ([`with_decoder`]), so a request knows whether a stored refusal came from an older decoder.

use std::fmt;
use std::sync::{Arc, OnceLock};

use rustdrive_application::Settings;
use rustdrive_thumbnails_wasmtime::{ThumbnailLimits, WasmThumbnailRenderer};

use crate::config::Config;
use crate::roles::{Role, RoleSet};

/// The embedded module, compiled once: `None` without a module, or when it does not load.
static COMPILED: OnceLock<Option<WasmThumbnailRenderer>> = OnceLock::new();

fn compiled() -> Option<&'static WasmThumbnailRenderer> {
    COMPILED
        .get_or_init(|| match WasmThumbnailRenderer::embedded(ThumbnailLimits::default()) {
            Ok(renderer) => renderer,
            Err(err) => {
                tracing::error!(error = %err, "thumbnails are off: the embedded decoder does not load");
                None
            }
        })
        .as_ref()
}

/// The `thumbnails.*` limits the renderer applies.
fn limits(config: &Config) -> ThumbnailLimits {
    let settings = config.thumbnails.settings();
    ThumbnailLimits {
        max_source_bytes: settings.max_source_bytes,
        max_pixels: settings.max_pixels,
        memory_bytes: settings.memory_bytes,
        timeout: settings.timeout,
        fuel: None,
    }
}

/// The renderer of thumbnails; `None` while thumbnails are off or the build embeds no decoder.
pub fn renderer(config: &Config) -> Option<Arc<WasmThumbnailRenderer>> {
    let enabled = config.thumbnails.enabled;
    enabled.then(|| decoder(config)).flatten()
}

/// The renderer of the pictures the model gateway receives (ai-metadata-pipeline AI6): the same
/// decoder and limits, whether or not thumbnails are on.
pub fn picture_renderer(config: &Config) -> Option<Arc<WasmThumbnailRenderer>> {
    let enabled = config.ai.enabled;
    enabled.then(|| decoder(config)).flatten()
}

/// The decoder under the configured limits; `None` when the build embeds none.
fn decoder(config: &Config) -> Option<Arc<WasmThumbnailRenderer>> {
    match compiled()?.with_limits(limits(config)) {
        Ok(renderer) => Some(Arc::new(renderer)),
        Err(err) => {
            tracing::error!(error = %err, "no picture is decoded: the decoder does not take the limits");
            None
        }
    }
}

/// `settings` with the decoder's version, which turns thumbnails on (TH12), and with whether
/// pictures can be described.
pub fn with_decoder(mut settings: Settings, config: &Config) -> Settings {
    use rustdrive_application::ports::ThumbnailRenderer as _;
    settings.thumbnails.decoder = renderer(config).map(|r| r.decoder_version());
    settings.ai.pictures = picture_renderer(config).is_some();
    settings
}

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
    fn the_decoder_version_follows_the_module_and_the_switch() {
        let mut config = Config::default();
        let settings = with_decoder(config.app_settings(), &config);
        let embedded = rustdrive_thumbnails_wasmtime::embedded_module().is_some();
        assert_eq!(settings.thumbnails.decoder.is_some(), embedded);
        config.thumbnails.enabled = false;
        let off = with_decoder(config.app_settings(), &config);
        assert_eq!(off.thumbnails.decoder, None, "off: no decoder is loaded");
        assert!(renderer(&config).is_none());
    }

    /// Describing pictures needs the module and its own switch, not the thumbnails'.
    #[test]
    fn pictures_are_described_without_thumbnails() {
        let mut config = Config::default();
        config.thumbnails.enabled = false;
        let pictures = |config: &Config| with_decoder(config.app_settings(), config).ai.pictures;
        assert!(!pictures(&config), "off: no decoder is loaded");
        config.ai.enabled = true;
        let embedded = rustdrive_thumbnails_wasmtime::embedded_module().is_some();
        assert_eq!(pictures(&config), embedded);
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
