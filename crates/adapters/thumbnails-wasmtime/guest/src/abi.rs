//! The module's exports. The host, for each file on a fresh instance:
//!
//! 1. `thumb_alloc(len)` returns where to write the file's `len` bytes in `memory`;
//! 2. `thumb_render(max_side, max_pixels)` returns 0 for a thumbnail, else a [`Refusal`](crate::Refusal) code;
//! 3. `thumb_output_ptr()` and `thumb_output_len()` locate the JPEG in `memory`.
//!
//! `thumb_version()` is [`DECODER_VERSION`]. A trap (a panic, an allocation past the host's
//! memory limit) ends the instance; the host judges it.

use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::{DECODER_VERSION, render};

static INPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static OUTPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn lock(buffer: &Mutex<Vec<u8>>) -> MutexGuard<'_, Vec<u8>> {
    buffer.lock().unwrap_or_else(PoisonError::into_inner)
}

fn address(buffer: &[u8]) -> u32 {
    u32::try_from(buffer.as_ptr().addr()).unwrap_or(0)
}

fn length(buffer: &[u8]) -> u32 {
    u32::try_from(buffer.len()).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn thumb_version() -> u32 {
    DECODER_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn thumb_alloc(len: u32) -> u32 {
    let mut input = lock(&INPUT);
    *input = vec![0; len as usize];
    address(&input)
}

#[unsafe(no_mangle)]
pub extern "C" fn thumb_render(max_side: u32, max_pixels: u64) -> u32 {
    let input = std::mem::take(&mut *lock(&INPUT));
    match render(&input, max_side, max_pixels) {
        Ok(output) => {
            *lock(&OUTPUT) = output.jpeg;
            0
        }
        Err(refusal) => refusal as u32,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn thumb_output_ptr() -> u32 {
    address(&lock(&OUTPUT))
}

#[unsafe(no_mangle)]
pub extern "C" fn thumb_output_len() -> u32 {
    length(&lock(&OUTPUT))
}
