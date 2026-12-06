//! Signing: a [`DataItem`] becomes a [`SignedItem`] (its header with the signature, its ID and
//! its data source). The data is read once to compute its deep hash and opened again when the
//! transport sends it, so nothing larger than one piece of it is held in memory.

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use rustdrive_application::error::AppError;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::{DataItem, ItemData};
use rustdrive_domain::ArweaveId;

use crate::ans104::{ItemError, ItemFields, item_id};
use crate::deep_hash::BlobHasher;
use crate::wallet::Wallet;

/// A signed data item ready to send.
#[derive(Debug, Clone)]
pub struct SignedItem {
    pub id: ArweaveId,
    pub raw_id: [u8; 32],
    /// Every byte before the data.
    pub header: Bytes,
    pub data: ItemData,
}

impl SignedItem {
    /// The item's size in bytes.
    pub fn len(&self) -> u64 {
        self.header.len() as u64 + self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// The whole item as a stream: header, then data.
    pub async fn open(&self) -> Result<ByteStream, AppError> {
        let header = stream::once(futures::future::ready(Ok(self.header.clone())));
        Ok(header.chain(open_data(&self.data).await?).boxed())
    }
}

/// Signs `item` with `wallet`.
pub async fn sign(wallet: &Wallet, item: DataItem) -> Result<SignedItem, AppError> {
    let fields = ItemFields::new(wallet.owner(), &item.tags, None, None).map_err(item_error)?;
    let data_hash = hash_data(&item.data).await?;
    let signature = wallet
        .sign(&fields.signature_data(&data_hash))
        .map_err(AppError::internal)?;
    let header = fields.header(&signature).map_err(item_error)?;
    let (raw_id, id) = item_id(&signature);
    Ok(SignedItem {
        id,
        raw_id,
        header: Bytes::from(header),
        data: item.data,
    })
}

/// The deep hash of the data, checking it has the length it declares.
async fn hash_data(data: &ItemData) -> Result<crate::deep_hash::Hash384, AppError> {
    let mut hasher = BlobHasher::new();
    let mut stream = open_data(data).await?;
    while let Some(piece) = stream.try_next().await? {
        hasher.update(&piece);
    }
    if hasher.len() != data.len() {
        return Err(AppError::internal(format!(
            "an item's data has {} bytes, not the {} it declares",
            hasher.len(),
            data.len()
        )));
    }
    Ok(hasher.finish())
}

/// The data's bytes, from wherever they come.
pub async fn open_data(data: &ItemData) -> Result<ByteStream, AppError> {
    Ok(match data {
        ItemData::Bytes(bytes) => {
            let bytes = bytes.clone();
            stream::once(futures::future::ready(Ok(bytes))).boxed()
        }
        ItemData::Ciphertext(source) => source.open().await?.into_stream(),
        ItemData::Plaintext(source) => source.open().await?,
    })
}

/// A tag set or item the specification refuses is the caller's mistake.
#[allow(clippy::needless_pass_by_value, reason = "used as a map_err function")]
pub fn item_error(err: ItemError) -> AppError {
    AppError::invalid(err.to_string())
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ports::Tag;

    use super::*;
    use crate::ans104;

    const TEST_WALLET: &[u8] = include_bytes!("../testdata/test-wallet.json");

    #[tokio::test]
    async fn a_signed_item_streams_back_as_a_valid_item() {
        let wallet = Wallet::from_jwk(TEST_WALLET).unwrap();
        let item = DataItem {
            tags: vec![Tag::new("Type", "proof-of-existence")],
            data: ItemData::Bytes(Bytes::from_static(b"{\"sha256\":\"00\"}")),
        };
        let signed = sign(&wallet, item).await.unwrap();
        let bytes: Vec<Bytes> = signed.open().await.unwrap().try_collect().await.unwrap();
        let bytes = bytes.concat();
        assert_eq!(bytes.len() as u64, signed.len());
        assert_eq!(ans104::verify(&bytes).unwrap(), signed.id);
    }

    #[tokio::test]
    async fn invalid_tags_are_refused_before_signing() {
        let wallet = Wallet::from_jwk(TEST_WALLET).unwrap();
        let item = DataItem {
            tags: vec![Tag::new("", "empty name")],
            data: ItemData::Bytes(Bytes::new()),
        };
        let err = sign(&wallet, item).await.unwrap_err();
        assert_eq!(
            err.code(),
            rustdrive_application::error::ErrorCode::InvalidRequest
        );
    }
}
