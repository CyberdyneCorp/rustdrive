//! The Arweave deep hash over SHA-384: what data-item and layer-1 transaction signatures cover.
//!
//! A blob hashes as `H(H("blob" + len) ‖ H(bytes))`; a list as a fold starting from
//! `H("list" + count)` with `acc = H(acc ‖ deep_hash(child))`. Lengths are decimal text. Data
//! too large to hold is hashed as a stream with [`BlobHasher`], so a 1 GiB archive is signed
//! without being buffered.

use sha2::{Digest, Sha384};

/// A SHA-384 digest.
pub type Hash384 = [u8; 48];

/// A value to deep-hash: bytes or a list of values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chunk<'a> {
    Blob(&'a [u8]),
    List(Vec<Chunk<'a>>),
}

/// The deep hash of `chunk`.
pub fn deep_hash(chunk: &Chunk<'_>) -> Hash384 {
    match chunk {
        Chunk::Blob(bytes) => blob(bytes),
        Chunk::List(children) => {
            let mut list = ListHasher::new(children.len());
            for child in children {
                list.push(&deep_hash(child));
            }
            list.finish()
        }
    }
}

/// The deep hash of one blob held in memory.
pub fn blob(bytes: &[u8]) -> Hash384 {
    let mut hasher = BlobHasher::new();
    hasher.update(bytes);
    hasher.finish()
}

/// The deep hash of a blob fed in pieces.
#[derive(Debug, Clone, Default)]
pub struct BlobHasher {
    hasher: Sha384,
    len: u64,
}

impl BlobHasher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
        self.len += bytes.len() as u64;
    }

    /// Bytes fed so far.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn finish(self) -> Hash384 {
        let tag = sha384(&[b"blob", self.len.to_string().as_bytes()]);
        sha384(&[&tag, &self.hasher.finalize()])
    }
}

/// The deep hash of a list whose children's deep hashes are pushed in order.
#[derive(Debug, Clone)]
pub struct ListHasher {
    acc: Hash384,
}

impl ListHasher {
    /// A list of `count` children.
    pub fn new(count: usize) -> Self {
        Self {
            acc: sha384(&[b"list", count.to_string().as_bytes()]),
        }
    }

    pub fn push(&mut self, child: &Hash384) {
        self.acc = sha384(&[&self.acc, child]);
    }

    pub fn finish(self) -> Hash384 {
        self.acc
    }
}

fn sha384(parts: &[&[u8]]) -> Hash384 {
    let mut hasher = Sha384::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_streamed_blob_hashes_like_one_in_memory() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let mut streamed = BlobHasher::new();
        for piece in data.chunks(777) {
            streamed.update(piece);
        }
        assert_eq!(streamed.len(), 10_000);
        assert_eq!(streamed.finish(), blob(&data));
    }

    #[test]
    fn a_list_is_not_the_concatenation_of_its_children() {
        let list = deep_hash(&Chunk::List(vec![Chunk::Blob(b"a"), Chunk::Blob(b"b")]));
        assert_ne!(list, blob(b"ab"));
        assert_ne!(
            deep_hash(&Chunk::List(Vec::new())),
            deep_hash(&Chunk::Blob(b""))
        );
    }
}
