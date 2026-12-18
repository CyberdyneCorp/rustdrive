//! The thumbnail decoder (thumbnails design TH3, TH4). Compiled to `wasm32-unknown-unknown`,
//! it is a core module with no imports: no files, network, clock or random numbers. The host
//! writes a file's bytes into the module's memory, asks for a thumbnail and reads back a JPEG
//! or a refusal code ([`abi`] on wasm32).
//!
//! [`render`] is the whole pipeline, also callable natively for the golden tests: the format
//! from the first bytes, the pixel count from the header before any pixel is decoded, the
//! first frame, the EXIF orientation, sRGB from an embedded RGB ICC profile, transparency on
//! white, at most `max_side` pixels on the longer side (never enlarged), JPEG at quality
//! [`QUALITY`] with nothing but pixels in it.

#[cfg(target_arch = "wasm32")]
mod abi;
mod color;
mod format;
mod pipeline;

pub use format::{Format, sniff};
pub use pipeline::render;

/// The decoder's version. Raise it with any change to the decoders or the pipeline, so that
/// files refused by an older version are tried again.
pub const DECODER_VERSION: u32 = 1;

/// JPEG quality of the thumbnails.
pub const QUALITY: u8 = 80;

/// Why a file has no thumbnail; the value is the code [`abi`] returns. Memory, time and crashes
/// are judged by the host, which sees the trap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Refusal {
    /// Not JPEG, PNG, WebP or GIF by its first bytes.
    Unsupported = 1,
    /// One of them, but it does not decode.
    Damaged = 2,
    /// More pixels than allowed, by the header.
    TooLarge = 3,
}

/// A thumbnail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}
