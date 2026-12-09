//! The local CID builder (decision C6): reproduces `ipfs add --cid-version=1 --raw-leaves`
//! with Kubo's defaults (256 KiB chunks, balanced layout, 174 links per node, dag-pb inner
//! nodes with UnixFS `File` data and `blocksizes`, a single-chunk file is its raw leaf), in
//! constant memory and without I/O.
//!
//! Task 1.4 chose a direct implementation over a crate: the dag-pb and UnixFS protobuf
//! messages Kubo writes for a file are a handful of fixed fields, so they are encoded by hand
//! over `sha2` (no new dependency), and the result is tested against CIDs from the pinned Kubo
//! CLI (`unixfs/tests.rs`, and `ipfs_kubo_unixfs_*` against the CLI itself in CI).
//!
//! How Kubo lays a file out (boxo `importer/balanced`): content is cut into 256 KiB chunks,
//! each a raw leaf (CIDv1, codec `raw`). One chunk (or none: the empty file) is the whole
//! file. Otherwise leaves are grouped 174 to a dag-pb node, those nodes 174 to a node one
//! level up, and so on: a complete 174-ary tree filled left to right whose last subtree may be
//! partial but still has every level (one leaf past a full level gets its own one-link
//! parent). The builder keeps one pending list of links per level and folds a full level into
//! its parent only when another link arrives, so memory stays at one chunk plus at most 174
//! links per level, whatever the size.

use rustdrive_domain::Cid;
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::ports::ipfs::CHUNK_SIZE;

/// Links per dag-pb node (`helpers.DefaultLinksPerBlock`).
pub const LINKS_PER_NODE: usize = 174;

/// Multicodec of a raw leaf and of a dag-pb node.
const RAW: u8 = 0x55;
const DAG_PB: u8 = 0x70;
/// Multihash code and length of SHA-256.
const SHA2_256: u8 = 0x12;
const DIGEST_LEN: u8 = 32;
/// UnixFS `DataType.File`.
const UNIXFS_FILE: u64 = 2;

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

impl Chunker {
    fn size(self) -> usize {
        let Chunker::Size(size) = self;
        usize::try_from(size.max(1)).unwrap_or(usize::MAX)
    }
}

/// A link to a finished block: its CID, the file bytes below it and its cumulative size.
#[derive(Debug, Clone)]
struct Link {
    cid: [u8; 36],
    /// UnixFS file bytes under this block (`blocksizes` entry of its parent).
    file_size: u64,
    /// The block's encoded size plus its children's (`Tsize`).
    tree_size: u64,
}

/// Computes the CID of a byte stream fed in pieces.
#[derive(Debug)]
pub struct UnixFsBuilder {
    chunker: Chunker,
    bytes: u64,
    /// The chunk being filled.
    chunk: Vec<u8>,
    /// `levels[0]` holds leaf links, `levels[i]` links to nodes of depth `i`.
    levels: Vec<Vec<Link>>,
}

impl UnixFsBuilder {
    pub fn new(chunker: Chunker) -> Self {
        Self {
            chunker,
            bytes: 0,
            chunk: Vec::with_capacity(chunker.size()),
            levels: Vec::new(),
        }
    }

    /// The chunker this builder splits with.
    pub fn chunker(&self) -> Chunker {
        self.chunker
    }

    /// Feeds the next bytes of the content.
    pub fn push(&mut self, mut bytes: &[u8]) {
        self.bytes += bytes.len() as u64;
        let size = self.chunker.size();
        while !bytes.is_empty() {
            // A full chunk becomes a leaf only once more content arrives: the last chunk of a
            // one-chunk file is the root itself.
            if self.chunk.len() == size {
                self.flush_chunk();
            }
            let take = (size - self.chunk.len()).min(bytes.len());
            self.chunk.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
        }
    }

    /// How many bytes were fed.
    pub fn len(&self) -> u64 {
        self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes == 0
    }

    /// Bytes the builder holds right now: the pending chunk and the pending links. Bounded by
    /// one chunk plus [`LINKS_PER_NODE`] links per level (the memory test checks it).
    pub fn buffered(&self) -> usize {
        let links: usize = self.levels.iter().map(Vec::len).sum();
        self.chunk.capacity() + links * std::mem::size_of::<Link>()
    }

    /// The CID of everything fed.
    pub fn finish(mut self) -> Result<Cid, AppError> {
        if self.levels.is_empty() {
            // Zero or one chunk: the raw leaf is the file.
            return Ok(cid_text(&cid_bytes(RAW, &self.chunk)));
        }
        self.flush_chunk();
        let mut depth = 0;
        while depth + 1 < self.levels.len() {
            let node = node_link(&std::mem::take(&mut self.levels[depth]));
            self.push_link(depth + 1, node);
            depth += 1;
        }
        let root = node_link(&self.levels[depth]);
        Ok(cid_text(&root.cid))
    }

    /// Turns the pending chunk into a leaf link at level 0.
    fn flush_chunk(&mut self) {
        let len = self.chunk.len() as u64;
        let leaf = Link {
            cid: cid_bytes(RAW, &self.chunk),
            file_size: len,
            tree_size: len,
        };
        self.chunk.clear();
        self.push_link(0, leaf);
    }

    /// Appends `link` to `depth`, first folding that level into a parent node if it is full.
    fn push_link(&mut self, depth: usize, link: Link) {
        if self.levels.len() <= depth {
            self.levels.resize_with(depth + 1, Vec::new);
        }
        if self.levels[depth].len() == LINKS_PER_NODE {
            let full = std::mem::take(&mut self.levels[depth]);
            self.push_link(depth + 1, node_link(&full));
        }
        self.levels[depth].push(link);
    }
}

/// The dag-pb node over `children` (UnixFS `File` with `filesize` and `blocksizes`), as a link.
fn node_link(children: &[Link]) -> Link {
    let file_size: u64 = children.iter().map(|c| c.file_size).sum();
    let block = encode_node(children, file_size);
    let below: u64 = children.iter().map(|c| c.tree_size).sum();
    Link {
        cid: cid_bytes(DAG_PB, &block),
        file_size,
        tree_size: block.len() as u64 + below,
    }
}

/// A dag-pb `PBNode` as boxo writes it: every link (`Hash`, an empty `Name`, `Tsize`), then
/// `Data`, the UnixFS message (`Type = File`, `filesize`, one unpacked `blocksizes` per link).
fn encode_node(children: &[Link], file_size: u64) -> Vec<u8> {
    let mut data = Vec::with_capacity(16 + children.len() * 5);
    put_varint_field(&mut data, 1, UNIXFS_FILE);
    put_varint_field(&mut data, 3, file_size);
    for child in children {
        put_varint_field(&mut data, 4, child.file_size);
    }
    let mut node = Vec::with_capacity(data.len() + children.len() * 48);
    for child in children {
        let mut link = Vec::with_capacity(48);
        put_bytes_field(&mut link, 1, &child.cid);
        put_bytes_field(&mut link, 2, b"");
        put_varint_field(&mut link, 3, child.tree_size);
        put_bytes_field(&mut node, 2, &link);
    }
    put_bytes_field(&mut node, 1, &data);
    node
}

/// Protobuf field `number` of wire type 0 (varint).
fn put_varint_field(out: &mut Vec<u8>, number: u64, value: u64) {
    put_varint(out, number << 3);
    put_varint(out, value);
}

/// Protobuf field `number` of wire type 2 (length-delimited).
fn put_bytes_field(out: &mut Vec<u8>, number: u64, bytes: &[u8]) {
    put_varint(out, (number << 3) | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    // The low byte of `value`, without a truncating cast.
    let low = |v: u64| v.to_le_bytes()[0];
    while value >= 0x80 {
        out.push(low(value) | 0x80);
        value >>= 7;
    }
    out.push(low(value));
}

/// The binary CIDv1 of `block` with `codec` and SHA-256: `[1, codec, 0x12, 32, digest..]`.
fn cid_bytes(codec: u8, block: &[u8]) -> [u8; 36] {
    let mut cid = [0u8; 36];
    cid[..4].copy_from_slice(&[0x01, codec, SHA2_256, DIGEST_LEN]);
    cid[4..].copy_from_slice(&Sha256::digest(block));
    cid
}

/// `b` + RFC 4648 base32, lower case, no padding (the `b` multibase).
fn cid_text(bytes: &[u8]) -> Cid {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::with_capacity(1 + bytes.len() * 8 / 5 + 1);
    out.push('b');
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[((buffer << (5 - bits)) & 31) as usize]));
    }
    Cid::parse(out).unwrap_or_else(|e| unreachable!("a CIDv1 in base32 is valid: {e}"))
}

#[cfg(test)]
mod tests;
