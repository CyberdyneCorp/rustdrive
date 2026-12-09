//! The layer-1 data merkle tree (`data_root`, chunk proofs) of a format-2 transaction, as
//! arweave-js builds it.
//!
//! Data is cut into 256 KiB chunks; when the bytes left after a full chunk would make a chunk
//! under 32 KiB, the last two chunks share the rest instead. A size that is a multiple of
//! 256 KiB ends with an empty chunk, which counts in the tree but is never uploaded. Leaves are
//! `H(H(chunk hash) ‖ H(end offset))`, branches `H(H(left) ‖ H(right) ‖ H(left end))` with
//! SHA-256 and offsets as 32-byte big-endian notes; an odd node moves up a layer unchanged.

use sha2::{Digest, Sha256};

pub const MAX_CHUNK: u64 = 256 * 1024;
pub const MIN_CHUNK: u64 = 32 * 1024;

pub type Hash256 = [u8; 32];

/// The chunk boundaries `[start, end)` of `size` bytes, the final (possibly empty) chunk
/// included.
pub fn chunk_ranges(size: u64) -> Vec<(u64, u64)> {
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while size - cursor >= MAX_CHUNK {
        let rest = size - cursor;
        let next = rest - MAX_CHUNK;
        let len = if next > 0 && next < MIN_CHUNK {
            rest.div_ceil(2)
        } else {
            MAX_CHUNK
        };
        ranges.push((cursor, cursor + len));
        cursor += len;
    }
    ranges.push((cursor, size));
    ranges
}

/// One chunk's proof: what `POST /chunk` sends as `offset` and `data_path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proof {
    /// The chunk's last byte offset (its end minus one).
    pub offset: u64,
    pub path: Vec<u8>,
}

/// A built tree: the root and one proof per chunk, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tree {
    pub root: Hash256,
    pub proofs: Vec<Proof>,
}

enum Node {
    Leaf {
        id: Hash256,
        data_hash: Hash256,
        end: u64,
    },
    Branch {
        id: Hash256,
        split: u64,
        end: u64,
        children: Box<(Node, Node)>,
    },
}

impl Node {
    fn id(&self) -> &Hash256 {
        match self {
            Node::Leaf { id, .. } | Node::Branch { id, .. } => id,
        }
    }

    fn end(&self) -> u64 {
        match self {
            Node::Leaf { end, .. } | Node::Branch { end, .. } => *end,
        }
    }
}

/// The tree over chunks given as `(SHA-256 of the chunk, end offset)`, in order (from
/// [`chunk_ranges`]; at least one).
pub fn build(chunks: &[(Hash256, u64)]) -> Tree {
    let mut layer: Vec<Node> = chunks
        .iter()
        .map(|(data_hash, end)| Node::Leaf {
            id: sha256(&[&sha256(&[data_hash]), &sha256(&[&note(*end)])]),
            data_hash: *data_hash,
            end: *end,
        })
        .collect();
    while layer.len() > 1 {
        layer = pair_up(layer);
    }
    let root = layer
        .pop()
        .unwrap_or_else(|| unreachable!("chunk_ranges yields a chunk"));
    let mut proofs = Vec::with_capacity(chunks.len());
    collect_proofs(&root, Vec::new(), &mut proofs);
    Tree {
        root: *root.id(),
        proofs,
    }
}

fn pair_up(layer: Vec<Node>) -> Vec<Node> {
    let mut next = Vec::with_capacity(layer.len().div_ceil(2));
    let mut nodes = layer.into_iter();
    while let Some(left) = nodes.next() {
        match nodes.next() {
            Some(right) => next.push(branch(left, right)),
            None => next.push(left),
        }
    }
    next
}

fn branch(left: Node, right: Node) -> Node {
    let split = left.end();
    Node::Branch {
        id: sha256(&[
            &sha256(&[left.id()]),
            &sha256(&[right.id()]),
            &sha256(&[&note(split)]),
        ]),
        split,
        end: right.end(),
        children: Box::new((left, right)),
    }
}

fn collect_proofs(node: &Node, prefix: Vec<u8>, out: &mut Vec<Proof>) {
    match node {
        Node::Leaf { data_hash, end, .. } => {
            let mut path = prefix;
            path.extend_from_slice(data_hash);
            path.extend_from_slice(&note(*end));
            out.push(Proof {
                offset: end.saturating_sub(1),
                path,
            });
        }
        Node::Branch {
            split, children, ..
        } => {
            let (left, right) = &**children;
            let mut path = prefix;
            path.extend_from_slice(left.id());
            path.extend_from_slice(right.id());
            path.extend_from_slice(&note(*split));
            collect_proofs(left, path.clone(), out);
            collect_proofs(right, path, out);
        }
    }
}

/// An offset as a 32-byte big-endian note.
fn note(value: u64) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[24..].copy_from_slice(&value.to_be_bytes());
    out
}

pub fn sha256(parts: &[&[u8]]) -> Hash256 {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_rebalance_a_small_tail_and_end_with_an_empty_chunk_on_a_boundary() {
        assert_eq!(chunk_ranges(0), [(0, 0)]);
        assert_eq!(chunk_ranges(1000), [(0, 1000)]);
        assert_eq!(
            chunk_ranges(MAX_CHUNK),
            [(0, MAX_CHUNK), (MAX_CHUNK, MAX_CHUNK)]
        );
        assert_eq!(
            chunk_ranges(MAX_CHUNK + 1),
            [(0, 131_073), (131_073, MAX_CHUNK + 1)]
        );
        let ranges = chunk_ranges(600_000);
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[2], (2 * MAX_CHUNK, 600_000));
    }

    #[test]
    fn one_chunk_is_its_own_root() {
        let hash = sha256(&[b"data"]);
        let tree = build(&[(hash, 4)]);
        assert_eq!(tree.proofs.len(), 1);
        assert_eq!(tree.proofs[0].offset, 3);
        assert_eq!(tree.proofs[0].path.len(), 64);
        assert_eq!(
            tree.root,
            sha256(&[&sha256(&[&hash]), &sha256(&[&note(4)])])
        );
    }
}
