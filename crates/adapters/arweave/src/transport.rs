//! The two transports of `arweave.mode` (decision C10).
//!
//! - `bundler`: each signed item is streamed to `POST {bundler_url}/tx` (Turbo-compatible,
//!   `application/octet-stream`); the bundler answers its ID, which must be ours.
//! - `direct`: the items go into one ANS-104 bundle, posted as a format-2 layer-1 transaction
//!   (`Bundle-Format: binary`, `Bundle-Version: 2.0.0`) whose data follows in 256 KiB
//!   `POST /chunk` calls, as arlocal and Arweave nodes accept. The bundle is read twice: once
//!   for the merkle root the transaction signs, once to upload its chunks.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::{Bytes, BytesMut};
use futures::{StreamExt, TryStreamExt, stream};
use rustdrive_application::error::AppError;
use rustdrive_application::ports::EgressMethod;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_domain::ArweaveId;
use serde::Deserialize;
use serde_json::json;

use crate::ans104::{bundle_header, item_id};
use crate::deep_hash::{Hash384, ListHasher, blob};
use crate::gateway::Gateway;
use crate::http::{Body, Http, invalid_answer, upload_limits};
use crate::items::SignedItem;
use crate::merkle::{self, Hash256, Tree};
use crate::wallet::Wallet;

/// Streams each item to the bundler.
pub(crate) async fn submit_to_bundler(
    http: &Http,
    bundler_url: &str,
    items: &[SignedItem],
) -> Result<(), AppError> {
    let url = format!("{}/tx", bundler_url.trim_end_matches('/'));
    for item in items {
        let headers = vec![(
            "content-type".to_owned(),
            "application/octet-stream".to_owned(),
        )];
        let body = Body::stream(item.open().await?, item.len());
        let answer = http
            .send(
                EgressMethod::Post,
                &url,
                headers,
                body,
                upload_limits(item.len()),
            )
            .await?
            .success("bundler upload")?;
        if answer.json::<Receipt>()?.id != item.id.as_str() {
            return Err(invalid_answer("the bundler acknowledged another item"));
        }
    }
    Ok(())
}

/// A bundler's answer to an upload.
#[derive(Deserialize)]
struct Receipt {
    id: String,
}

/// Posts the items as one bundle in a layer-1 transaction; the transaction's ID.
pub(crate) async fn submit_direct(
    gateway: &Gateway,
    wallet: &Wallet,
    items: &[SignedItem],
) -> Result<ArweaveId, AppError> {
    let entries: Vec<_> = items.iter().map(|i| (i.len(), i.raw_id)).collect();
    let header = Bytes::from(bundle_header(&entries));
    let size = header.len() as u64 + items.iter().map(SignedItem::len).sum::<u64>();
    let ranges = merkle::chunk_ranges(size);
    let tree = merkle::build(&hash_chunks(open_bundle(&header, items), &ranges).await?);
    let tx = Layer1 {
        owner: wallet.owner(),
        last_tx: gateway.tx_anchor().await?,
        reward: gateway.price(size).await?.to_string(),
        data_size: size,
        data_root: tree.root,
    };
    let signature = wallet
        .sign(&tx.signature_data()?)
        .map_err(AppError::internal)?;
    let (_, id) = item_id(&signature);
    gateway.post_tx(&tx.to_json(&id, &signature)).await?;
    upload_chunks(gateway, open_bundle(&header, items), &ranges, &tree, size).await?;
    Ok(id)
}

/// The bundle's bytes: its header, then each item.
fn open_bundle(header: &Bytes, items: &[SignedItem]) -> ByteStream {
    let head = stream::once(futures::future::ready(Ok(header.clone())));
    let items = items.to_vec();
    let bodies = stream::iter(items)
        .then(|item| async move { item.open().await })
        .map_err(|e| rustdrive_application::ports::blob_store::BlobError::Transport(e.to_string()))
        .try_flatten();
    head.chain(bodies).boxed()
}

async fn hash_chunks(
    stream: ByteStream,
    ranges: &[(u64, u64)],
) -> Result<Vec<(Hash256, u64)>, AppError> {
    let mut chunks = Chunks::new(stream);
    let mut hashes = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        let chunk = chunks.take(end - start).await?;
        hashes.push((merkle::sha256(&[&chunk]), *end));
    }
    chunks.finish().await?;
    Ok(hashes)
}

async fn upload_chunks(
    gateway: &Gateway,
    stream: ByteStream,
    ranges: &[(u64, u64)],
    tree: &Tree,
    size: u64,
) -> Result<(), AppError> {
    let mut chunks = Chunks::new(stream);
    let root = URL_SAFE_NO_PAD.encode(tree.root);
    for ((start, end), proof) in ranges.iter().zip(&tree.proofs) {
        let chunk = chunks.take(end - start).await?;
        if chunk.is_empty() {
            continue;
        }
        gateway
            .post_chunk(&json!({
                "data_root": root,
                "data_size": size.to_string(),
                "data_path": URL_SAFE_NO_PAD.encode(&proof.path),
                "offset": proof.offset.to_string(),
                "chunk": URL_SAFE_NO_PAD.encode(&chunk),
            }))
            .await?;
    }
    chunks.finish().await
}

/// Cuts a stream into pieces of exact sizes.
struct Chunks {
    stream: ByteStream,
    buf: BytesMut,
}

impl Chunks {
    fn new(stream: ByteStream) -> Self {
        Self {
            stream,
            buf: BytesMut::new(),
        }
    }

    async fn take(&mut self, len: u64) -> Result<Bytes, AppError> {
        let len = usize::try_from(len).map_err(AppError::internal)?;
        while self.buf.len() < len {
            match self.stream.try_next().await? {
                Some(piece) => self.buf.extend_from_slice(&piece),
                None => return Err(AppError::internal("the bundle ended before its size")),
            }
        }
        Ok(self.buf.split_to(len).freeze())
    }

    /// Fails if bytes are left over.
    async fn finish(mut self) -> Result<(), AppError> {
        if self.buf.is_empty() && self.stream.try_next().await?.is_none() {
            Ok(())
        } else {
            Err(AppError::internal("the bundle is longer than its size"))
        }
    }
}

/// A format-2 layer-1 transaction carrying a bundle, without a transfer.
struct Layer1<'a> {
    owner: &'a [u8],
    last_tx: String,
    reward: String,
    data_size: u64,
    data_root: Hash256,
}

impl Layer1<'_> {
    const TAGS: [(&'static str, &'static str); 2] =
        [("Bundle-Format", "binary"), ("Bundle-Version", "2.0.0")];

    fn signature_data(&self) -> Result<Hash384, AppError> {
        let last_tx = URL_SAFE_NO_PAD
            .decode(&self.last_tx)
            .map_err(|_| invalid_answer("the transaction anchor is not base64url"))?;
        Ok(layer1_signature_data(&Layer1Fields {
            owner: self.owner,
            reward: &self.reward,
            last_tx: &last_tx,
            tags: &Self::TAGS,
            data_size: self.data_size,
            data_root: &self.data_root,
        }))
    }

    fn to_json(&self, id: &ArweaveId, signature: &[u8]) -> serde_json::Value {
        let b64 = |b: &[u8]| URL_SAFE_NO_PAD.encode(b);
        let tags: Vec<_> = Self::TAGS
            .iter()
            .map(|(n, v)| json!({ "name": b64(n.as_bytes()), "value": b64(v.as_bytes()) }))
            .collect();
        json!({
            "format": 2,
            "id": id.as_str(),
            "last_tx": self.last_tx,
            "owner": b64(self.owner),
            "tags": tags,
            "target": "",
            "quantity": "0",
            "data": "",
            "data_size": self.data_size.to_string(),
            "data_root": b64(&self.data_root),
            "reward": self.reward,
            "signature": b64(signature),
        })
    }
}

/// The fields a format-2 transaction without target or quantity signs.
pub(crate) struct Layer1Fields<'a> {
    pub owner: &'a [u8],
    pub reward: &'a str,
    pub last_tx: &'a [u8],
    pub tags: &'a [(&'a str, &'a str)],
    pub data_size: u64,
    pub data_root: &'a [u8],
}

/// The deep hash of `[format, owner, target, quantity, reward, last_tx, tags, data_size,
/// data_root]`.
pub(crate) fn layer1_signature_data(tx: &Layer1Fields<'_>) -> Hash384 {
    let mut tags = ListHasher::new(tx.tags.len());
    for (name, value) in tx.tags {
        let mut pair = ListHasher::new(2);
        pair.push(&blob(name.as_bytes()));
        pair.push(&blob(value.as_bytes()));
        tags.push(&pair.finish());
    }
    let mut list = ListHasher::new(9);
    list.push(&blob(b"2"));
    list.push(&blob(tx.owner));
    list.push(&blob(b""));
    list.push(&blob(b"0"));
    list.push(&blob(tx.reward.as_bytes()));
    list.push(&blob(tx.last_tx));
    list.push(&tags.finish());
    list.push(&blob(tx.data_size.to_string().as_bytes()));
    list.push(&blob(tx.data_root));
    list.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(parts: &[&'static [u8]]) -> ByteStream {
        let parts: Vec<_> = parts.iter().map(|p| Ok(Bytes::from_static(p))).collect();
        stream::iter(parts).boxed()
    }

    #[tokio::test]
    async fn chunks_cut_exact_sizes_across_pieces() {
        let mut chunks = Chunks::new(pieces(&[b"abc", b"defg", b"h"]));
        assert_eq!(&chunks.take(2).await.unwrap()[..], b"ab");
        assert_eq!(&chunks.take(5).await.unwrap()[..], b"cdefg");
        assert_eq!(&chunks.take(0).await.unwrap()[..], b"");
        assert_eq!(&chunks.take(1).await.unwrap()[..], b"h");
        chunks.finish().await.unwrap();
    }

    #[tokio::test]
    async fn a_stream_shorter_or_longer_than_its_ranges_fails() {
        let mut short = Chunks::new(pieces(&[b"ab"]));
        assert!(short.take(3).await.is_err());
        let mut long = Chunks::new(pieces(&[b"abc"]));
        long.take(2).await.unwrap();
        assert!(long.finish().await.is_err());
    }
}
