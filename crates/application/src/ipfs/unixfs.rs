//! The local CID builder (decision C6): reproduces `ipfs add --cid-version=1 --raw-leaves`
//! with Kubo's defaults (256 KiB chunks, balanced layout, 174 links per node, dag-pb inner
//! nodes with UnixFS `File` data and `blocksizes`, a single-chunk file is its raw leaf), in
//! constant memory and without I/O.
//!
//! Wave 1 fixes the signatures only; W2-IPFS-PIN implements the builder (task 1.4) and tests
//! it against CIDs from the pinned Kubo CLI. Until then [`UnixFsBuilder::finish`] answers 501,
//! so no caller can record an unchecked CID.

use rustdrive_domain::Cid;

use crate::error::AppError;
use crate::ports::ipfs::CHUNK_SIZE;

/// How content is split into leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chunker {
    /// Fixed-size chunks of this many bytes (`size-262144` is Kubo's default).
    Size(u32),
}

impl Default for Chunker {
    fn default() -> Self {
        Chunker::Size(CHUNK_SIZE)
    }
}

/// Computes the CID of a byte stream fed in pieces.
#[derive(Debug)]
pub struct UnixFsBuilder {
    chunker: Chunker,
    bytes: u64,
}

impl UnixFsBuilder {
    pub fn new(chunker: Chunker) -> Self {
        Self { chunker, bytes: 0 }
    }

    /// The chunker this builder splits with.
    pub fn chunker(&self) -> Chunker {
        self.chunker
    }

    /// Feeds the next bytes of the content.
    pub fn push(&mut self, bytes: &[u8]) {
        self.bytes += bytes.len() as u64;
    }

    /// How many bytes were fed.
    pub fn len(&self) -> u64 {
        self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes == 0
    }

    /// The CID of everything fed.
    pub fn finish(self) -> Result<Cid, AppError> {
        Err(AppError::not_implemented("the local UnixFS builder"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wave_one_stub_refuses_to_produce_a_cid() {
        let mut builder = UnixFsBuilder::new(Chunker::default());
        builder.push(b"hello");
        assert_eq!(builder.len(), 5);
        assert_eq!(builder.chunker(), Chunker::Size(262_144));
        let err = builder.finish().unwrap_err();
        assert_eq!(err.code(), crate::error::ErrorCode::NotImplemented);
    }
}
