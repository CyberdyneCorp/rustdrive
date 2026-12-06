use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use rustdrive_domain::{Cid, IpfsMode, IpnsName};
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::ipfs::unixfs::{Chunker, UnixFsBuilder};
use crate::ports::blob_store::{ByteRange, ByteStream};
use crate::ports::ipfs::{
    AddOptions, DirectoryEntry, IpfsKey, IpfsNodeInfo, IpfsPinStatus, IpfsPort,
};
use crate::ports::kms::KeyMaterial;
use crate::publishing::CiphertextStream;

/// An in-memory IPFS node. `add` answers Kubo's CID for the content, computed with the local
/// UnixFS builder (`crate::ipfs::unixfs`, decision C5). [`FakeIpfs::answer_next_add`]
/// scripts a different CID (the `cid_mismatch` path) and [`FakeIpfs::go_down`] makes every
/// call `unavailable`.
#[derive(Debug, Default)]
pub struct FakeIpfs {
    state: Mutex<IpfsState>,
}

#[derive(Debug, Default)]
struct IpfsState {
    blocks: BTreeMap<Cid, Bytes>,
    directories: BTreeMap<Cid, Vec<(String, Cid)>>,
    pins: BTreeSet<Cid>,
    keys: BTreeMap<String, (Vec<u8>, IpnsName)>,
    names: BTreeMap<IpnsName, (Cid, Duration)>,
    next_add: Option<Cid>,
    down: bool,
}

/// The multicodec of a dag-pb node (a stand-in directory root).
const DAG_PB: u8 = 0x70;

impl FakeIpfs {
    /// The next `add` returns `cid` whatever the content.
    pub fn answer_next_add(&self, cid: Cid) {
        self.lock().next_add = Some(cid);
    }

    /// Every call fails with `unavailable` until [`Self::come_back`].
    pub fn go_down(&self) {
        self.lock().down = true;
    }

    pub fn come_back(&self) {
        self.lock().down = false;
    }

    /// The pinned CIDs.
    pub fn pins(&self) -> BTreeSet<Cid> {
        self.lock().pins.clone()
    }

    /// The bytes stored under `cid`, if any.
    pub fn content(&self, cid: &Cid) -> Option<Bytes> {
        self.lock().blocks.get(cid).cloned()
    }

    /// Where the IPNS name points, and the record's lifetime.
    pub fn resolve(&self, name: &IpnsName) -> Option<(Cid, Duration)> {
        self.lock().names.get(name).cloned()
    }

    /// The paths of a directory added with `add_directory`.
    pub fn directory(&self, cid: &Cid) -> Option<Vec<String>> {
        let state = self.lock();
        let entries = state.directories.get(cid)?;
        Some(entries.iter().map(|(path, _)| path.clone()).collect())
    }

    /// The CID `add` gives `bytes`: Kubo's `ipfs add --cid-version=1 --raw-leaves`.
    pub fn cid_of(bytes: &[u8]) -> Cid {
        let mut builder = UnixFsBuilder::new(Chunker::default());
        builder.push(bytes);
        builder
            .finish()
            .unwrap_or_else(|e| panic!("the UnixFS builder computes a CID: {e}"))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, IpfsState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn up(&self) -> Result<std::sync::MutexGuard<'_, IpfsState>, AppError> {
        let state = self.lock();
        if state.down {
            return Err(AppError::unavailable("the IPFS node is unreachable"));
        }
        Ok(state)
    }
}

/// `b` + lower-case base32 of `[0x01, codec, 0x12, 0x20, digest]`.
fn cid_v1(codec: u8, digest: &[u8]) -> Cid {
    let mut bytes = vec![0x01, codec, 0x12, 0x20];
    bytes.extend_from_slice(digest);
    let text = format!("b{}", base32_lower(&bytes));
    Cid::parse(text).unwrap_or_else(|e| panic!("a CIDv1 is valid: {e}"))
}

/// RFC 4648 base32, lower case, no padding (the `b` multibase).
fn base32_lower(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::with_capacity(bytes.len() * 8 / 5 + 1);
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
    out
}

async fn collect(stream: ByteStream) -> Result<Bytes, AppError> {
    let chunks: Vec<Bytes> = stream.try_collect().await.map_err(AppError::from)?;
    Ok(Bytes::from(chunks.concat()))
}

/// A stand-in key name for an imported key: `k` + base36-ish digits of its hash.
fn ipns_name_of(key: &[u8]) -> IpnsName {
    let digest = Sha256::digest(key);
    let digits: String = digest
        .iter()
        .map(|b| char::from_digit(u32::from(b % 36), 36).unwrap_or('0'))
        .collect();
    IpnsName::parse(format!("k51{digits}"))
        .unwrap_or_else(|e| panic!("a fake IPNS name is valid: {e}"))
}

#[async_trait]
impl IpfsPort for FakeIpfs {
    async fn add(&self, content: CiphertextStream, _: AddOptions) -> Result<Cid, AppError> {
        drop(self.up()?);
        let bytes = collect(content.into_stream()).await?;
        let mut state = self.up()?;
        let cid = state
            .next_add
            .take()
            .unwrap_or_else(|| Self::cid_of(&bytes));
        state.blocks.insert(cid.clone(), bytes);
        Ok(cid)
    }

    async fn add_directory(&self, entries: Vec<DirectoryEntry>) -> Result<Cid, AppError> {
        drop(self.up()?);
        let mut listing = Vec::with_capacity(entries.len());
        let mut hasher = Sha256::new();
        let mut files = Vec::with_capacity(entries.len());
        for entry in entries {
            let bytes = collect(entry.content).await?;
            let cid = Self::cid_of(&bytes);
            hasher.update(entry.path.as_str().as_bytes());
            hasher.update(cid.as_str().as_bytes());
            listing.push((entry.path.as_str().to_owned(), cid.clone()));
            files.push((cid, bytes));
        }
        let root = cid_v1(DAG_PB, &hasher.finalize());
        let mut state = self.up()?;
        state.blocks.extend(files);
        state.directories.insert(root.clone(), listing);
        Ok(root)
    }

    async fn pin(&self, cid: &Cid) -> Result<(), AppError> {
        let mut state = self.up()?;
        if !state.blocks.contains_key(cid) && !state.directories.contains_key(cid) {
            return Err(AppError::unavailable("the content is not on the node"));
        }
        state.pins.insert(cid.clone());
        Ok(())
    }

    async fn unpin(&self, cid: &Cid) -> Result<(), AppError> {
        self.up()?.pins.remove(cid);
        Ok(())
    }

    async fn pin_status(&self, cid: &Cid) -> Result<IpfsPinStatus, AppError> {
        let pinned = self.up()?.pins.contains(cid);
        Ok(if pinned {
            IpfsPinStatus::Pinned
        } else {
            IpfsPinStatus::NotPinned
        })
    }

    async fn cat_range(&self, cid: &Cid, range: ByteRange) -> Result<ByteStream, AppError> {
        let bytes = self
            .up()?
            .blocks
            .get(cid)
            .cloned()
            .ok_or_else(AppError::not_found)?;
        let len = bytes.len() as u64;
        if range.start >= len {
            return Err(crate::ports::blob_store::BlobError::RangeNotSatisfiable.into());
        }
        let end = range.end_inclusive.min(len - 1);
        let start = usize::try_from(range.start).map_err(AppError::internal)?;
        let end = usize::try_from(end).map_err(AppError::internal)?;
        let slice = bytes.slice(start..=end);
        Ok(stream::iter([Ok(slice)]).boxed())
    }

    async fn import_key(&self, name: &str, key: &KeyMaterial) -> Result<IpnsName, AppError> {
        let mut state = self.up()?;
        if let Some((existing, ipns)) = state.keys.get(name) {
            return if existing == key.expose() {
                Ok(ipns.clone())
            } else {
                Err(AppError::conflict("a different key has this name"))
            };
        }
        let ipns = ipns_name_of(key.expose());
        state
            .keys
            .insert(name.to_owned(), (key.expose().to_vec(), ipns.clone()));
        Ok(ipns)
    }

    async fn remove_key(&self, name: &str) -> Result<(), AppError> {
        self.up()?.keys.remove(name);
        Ok(())
    }

    async fn list_keys(&self) -> Result<Vec<IpfsKey>, AppError> {
        let state = self.up()?;
        Ok(state
            .keys
            .iter()
            .map(|(name, (_, ipns))| IpfsKey {
                name: name.clone(),
                ipns: ipns.clone(),
            })
            .collect())
    }

    async fn name_publish(
        &self,
        key: &str,
        cid: &Cid,
        lifetime: Duration,
    ) -> Result<IpnsName, AppError> {
        let mut state = self.up()?;
        let ipns = state
            .keys
            .get(key)
            .map(|(_, ipns)| ipns.clone())
            .ok_or_else(|| AppError::invalid("no such key on the node"))?;
        state.names.insert(ipns.clone(), (cid.clone(), lifetime));
        Ok(ipns)
    }

    async fn readiness(&self) -> Result<IpfsNodeInfo, AppError> {
        drop(self.up()?);
        Ok(IpfsNodeInfo {
            mode: IpfsMode::Sidecar,
            peer_id: "12D3KooWFakeIpfsNode".into(),
            version: "fake".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_content_gets_kubos_raw_leaf_cid() {
        // `printf hello | ipfs add --cid-version=1 --raw-leaves -Q`
        let cid = FakeIpfs::cid_of(b"hello");
        assert_eq!(
            cid.as_str(),
            "bafkreibm6jg3ux5qumhcn2b3flc3tyu6dmlb4xa7u5bf44yegnrjhc4yeq"
        );
        assert_eq!(base32_lower(b"f"), "my");
        assert_eq!(base32_lower(b"foobar"), "mzxw6ytboi");
    }
}
