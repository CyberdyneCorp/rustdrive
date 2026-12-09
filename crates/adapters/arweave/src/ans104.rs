//! ANS-104 data items and bundles, signature type 1 (Arweave RSA-PSS, 512-byte signature and
//! owner).
//!
//! A data item is `type (u16 LE) ‖ signature ‖ owner ‖ target? ‖ anchor? ‖ tag count (u64 LE)
//! ‖ tag bytes (u64 LE) ‖ tags (Avro) ‖ data`, where target and anchor are a presence byte
//! followed by 32 bytes when present. Its signature covers the deep hash of
//! `["dataitem", "1", "1", owner, target, anchor, tags, data]` (absent fields are empty), and
//! its ID is the base64url SHA-256 of the signature. A bundle is `count (u256 LE) ‖ (size
//! (u256 LE) ‖ id (32 bytes))* ‖ items`.
//!
//! The header (everything before the data) is built in memory; the data is hashed and sent as
//! a stream by the adapter. [`parse`] and [`verify`] read a whole item back, for tests and the
//! bundler stub.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustdrive_application::ports::Tag;
use rustdrive_domain::ArweaveId;
use sha2::{Digest, Sha256};

use crate::deep_hash::{Hash384, ListHasher, blob};
use crate::wallet::{self, OWNER_LEN};

/// Signature type 1: Arweave (RSA-PSS, 4096-bit).
pub const SIGNATURE_TYPE: u16 = 1;
pub const SIGNATURE_LEN: usize = 512;
/// Tag limits of the specification.
pub const MAX_TAGS: usize = 128;
pub const MAX_TAG_NAME: usize = 1024;
pub const MAX_TAG_VALUE: usize = 3072;
/// Most bytes of encoded tags arbundles' verifier accepts.
pub const MAX_TAG_BYTES: usize = 4096;

/// A malformed item or tag set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ItemError {
    #[error("invalid tags: {0}")]
    Tags(&'static str),
    #[error("invalid data item: {0}")]
    Malformed(&'static str),
    #[error("the data item's signature does not verify")]
    Signature,
}

/// The signed fields of a data item, without its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemFields {
    owner: Vec<u8>,
    target: Option<[u8; 32]>,
    anchor: Option<[u8; 32]>,
    tag_count: usize,
    raw_tags: Vec<u8>,
}

impl ItemFields {
    /// Fields for an item by `owner` (a 512-byte modulus).
    pub fn new(
        owner: &[u8],
        tags: &[Tag],
        target: Option<[u8; 32]>,
        anchor: Option<[u8; 32]>,
    ) -> Result<Self, ItemError> {
        if owner.len() != OWNER_LEN {
            return Err(ItemError::Malformed("the owner is not 512 bytes"));
        }
        Ok(Self {
            owner: owner.to_vec(),
            target,
            anchor,
            tag_count: tags.len(),
            raw_tags: encode_tags(tags)?,
        })
    }

    /// What the signature covers, given the deep hash of the data
    /// ([`crate::deep_hash::BlobHasher`]).
    pub fn signature_data(&self, data_hash: &Hash384) -> Hash384 {
        let optional = |field: &Option<[u8; 32]>| blob(field.as_ref().map_or(&[][..], |f| &f[..]));
        let mut list = ListHasher::new(8);
        list.push(&blob(b"dataitem"));
        list.push(&blob(b"1"));
        list.push(&blob(SIGNATURE_TYPE.to_string().as_bytes()));
        list.push(&blob(&self.owner));
        list.push(&optional(&self.target));
        list.push(&optional(&self.anchor));
        list.push(&blob(&self.raw_tags));
        list.push(data_hash);
        list.finish()
    }

    /// The item's bytes before its data, carrying `signature`.
    pub fn header(&self, signature: &[u8]) -> Result<Vec<u8>, ItemError> {
        if signature.len() != SIGNATURE_LEN {
            return Err(ItemError::Malformed("the signature is not 512 bytes"));
        }
        let mut out =
            Vec::with_capacity(2 + SIGNATURE_LEN + OWNER_LEN + 66 + 16 + self.raw_tags.len());
        out.extend_from_slice(&SIGNATURE_TYPE.to_le_bytes());
        out.extend_from_slice(signature);
        out.extend_from_slice(&self.owner);
        for field in [&self.target, &self.anchor] {
            match field {
                Some(bytes) => {
                    out.push(1);
                    out.extend_from_slice(bytes);
                }
                None => out.push(0),
            }
        }
        out.extend_from_slice(&(self.tag_count as u64).to_le_bytes());
        out.extend_from_slice(&(self.raw_tags.len() as u64).to_le_bytes());
        out.extend_from_slice(&self.raw_tags);
        Ok(out)
    }
}

/// The ID of the item (or layer-1 transaction) carrying `signature`.
pub fn item_id(signature: &[u8]) -> ([u8; 32], ArweaveId) {
    let raw: [u8; 32] = Sha256::digest(signature).into();
    let id = ArweaveId::parse(URL_SAFE_NO_PAD.encode(raw))
        .unwrap_or_else(|e| unreachable!("32 bytes in base64url are an ID: {e}"));
    (raw, id)
}

/// The Avro encoding of `tags` (an array of `{name: string, value: string}` records); no tags
/// encode as nothing, as arbundles does.
pub fn encode_tags(tags: &[Tag]) -> Result<Vec<u8>, ItemError> {
    if tags.len() > MAX_TAGS {
        return Err(ItemError::Tags("more than 128 tags"));
    }
    let mut out = Vec::new();
    if tags.is_empty() {
        return Ok(out);
    }
    zigzag(&mut out, tags.len() as u64);
    for tag in tags {
        check_tag(tag)?;
        for field in [&tag.name, &tag.value] {
            zigzag(&mut out, field.len() as u64);
            out.extend_from_slice(field.as_bytes());
        }
    }
    out.push(0);
    if out.len() > MAX_TAG_BYTES {
        return Err(ItemError::Tags("the tags take more than 4096 bytes"));
    }
    Ok(out)
}

fn check_tag(tag: &Tag) -> Result<(), ItemError> {
    if tag.name.is_empty() || tag.name.len() > MAX_TAG_NAME {
        return Err(ItemError::Tags(
            "a tag name is empty or longer than 1024 bytes",
        ));
    }
    if tag.value.is_empty() || tag.value.len() > MAX_TAG_VALUE {
        return Err(ItemError::Tags(
            "a tag value is empty or longer than 3072 bytes",
        ));
    }
    Ok(())
}

/// Avro `long`: zigzag, then base-128 little-endian.
fn zigzag(out: &mut Vec<u8>, value: u64) {
    // Lengths and counts here are far below 2^62, so the zigzag of n is 2n.
    let mut n = value << 1;
    while n >= 0x80 {
        out.push(low_byte(n) | 0x80);
        n >>= 7;
    }
    out.push(low_byte(n));
}

/// The low seven bits of `n`.
fn low_byte(n: u64) -> u8 {
    u8::try_from(n & 0x7f).unwrap_or_else(|_| unreachable!("masked to seven bits"))
}

/// Decodes Avro-encoded tags (blocks of records, a zero count ending the array).
pub fn decode_tags(mut bytes: &[u8]) -> Result<Vec<Tag>, ItemError> {
    let mut tags = Vec::new();
    if bytes.is_empty() {
        return Ok(tags);
    }
    loop {
        let count = read_long(&mut bytes)?;
        if count == 0 {
            break;
        }
        for _ in 0..count.unsigned_abs() {
            let name = read_string(&mut bytes)?;
            let value = read_string(&mut bytes)?;
            tags.push(Tag { name, value });
        }
        if count < 0 {
            // A negative count is followed by the block's size in bytes.
            read_long(&mut bytes)?;
        }
    }
    if bytes.is_empty() {
        Ok(tags)
    } else {
        Err(ItemError::Tags("bytes after the tags"))
    }
}

fn read_long(bytes: &mut &[u8]) -> Result<i64, ItemError> {
    let mut n: u64 = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes
            .split_first()
            .ok_or(ItemError::Tags("truncated tags"))?;
        *bytes = rest;
        n |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            #[allow(clippy::cast_possible_wrap, reason = "zigzag decoding")]
            return Ok((n >> 1) as i64 ^ -((n & 1) as i64));
        }
    }
    Err(ItemError::Tags("an overlong number in the tags"))
}

fn read_string(bytes: &mut &[u8]) -> Result<String, ItemError> {
    let len =
        usize::try_from(read_long(bytes)?).map_err(|_| ItemError::Tags("a negative length"))?;
    if len > bytes.len() {
        return Err(ItemError::Tags("truncated tags"));
    }
    let (text, rest) = bytes.split_at(len);
    *bytes = rest;
    String::from_utf8(text.to_vec()).map_err(|_| ItemError::Tags("a tag is not UTF-8"))
}

/// A data item read back from its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedItem<'a> {
    pub signature: &'a [u8],
    pub owner: &'a [u8],
    pub target: Option<[u8; 32]>,
    pub anchor: Option<[u8; 32]>,
    pub tags: Vec<Tag>,
    pub raw_tags: &'a [u8],
    pub data: &'a [u8],
}

impl ParsedItem<'_> {
    pub fn id(&self) -> ArweaveId {
        item_id(self.signature).1
    }

    /// The fields as signed.
    pub fn fields(&self) -> Result<ItemFields, ItemError> {
        ItemFields::new(self.owner, &self.tags, self.target, self.anchor)
    }
}

/// Reads a signature-type-1 data item.
pub fn parse(bytes: &[u8]) -> Result<ParsedItem<'_>, ItemError> {
    let mut reader = Reader(bytes);
    let kind = reader.take(2)?;
    if u16::from_le_bytes([kind[0], kind[1]]) != SIGNATURE_TYPE {
        return Err(ItemError::Malformed("not signature type 1"));
    }
    let signature = reader.take(SIGNATURE_LEN)?;
    let owner = reader.take(OWNER_LEN)?;
    let target = reader.optional()?;
    let anchor = reader.optional()?;
    let tag_count = reader.u64()?;
    let tag_len = usize::try_from(reader.u64()?)
        .map_err(|_| ItemError::Malformed("the tag length overflows"))?;
    let raw_tags = reader.take(tag_len)?;
    let tags = decode_tags(raw_tags)?;
    if tags.len() as u64 != tag_count {
        return Err(ItemError::Tags("the tag count does not match the tags"));
    }
    Ok(ParsedItem {
        signature,
        owner,
        target,
        anchor,
        tags,
        raw_tags,
        data: reader.0,
    })
}

/// Parses `bytes` and checks the signature over every field; the item's ID on success.
pub fn verify(bytes: &[u8]) -> Result<ArweaveId, ItemError> {
    let item = parse(bytes)?;
    let message = item.fields()?.signature_data(&blob(item.data));
    if wallet::verify(item.owner, &message, item.signature) {
        Ok(item.id())
    } else {
        Err(ItemError::Signature)
    }
}

/// The header of a bundle of items of these `(size, raw id)`.
pub fn bundle_header(entries: &[(u64, [u8; 32])]) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + 64 * entries.len());
    out.extend_from_slice(&u256_le(entries.len() as u64));
    for (size, id) in entries {
        out.extend_from_slice(&u256_le(*size));
        out.extend_from_slice(id);
    }
    out
}

fn u256_le(value: u64) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..8].copy_from_slice(&value.to_le_bytes());
    out
}

/// Splits a bundle into its items' bytes, checking the header against them.
pub fn split_bundle(bytes: &[u8]) -> Result<Vec<&[u8]>, ItemError> {
    let mut reader = Reader(bytes);
    let count = usize::try_from(read_u256(&mut reader)?)
        .map_err(|_| ItemError::Malformed("too many items"))?;
    let mut entries = Vec::new();
    for _ in 0..count {
        let size = usize::try_from(read_u256(&mut reader)?)
            .map_err(|_| ItemError::Malformed("an item is too large"))?;
        entries.push((size, reader.take(32)?));
    }
    let mut items = Vec::with_capacity(count);
    for (size, id) in entries {
        let item = reader.take(size)?;
        if parse(item)?.id().as_str() != URL_SAFE_NO_PAD.encode(id) {
            return Err(ItemError::Malformed(
                "an item's ID does not match the header",
            ));
        }
        items.push(item);
    }
    Ok(items)
}

fn read_u256(reader: &mut Reader<'_>) -> Result<u64, ItemError> {
    let bytes = reader.take(32)?;
    if bytes[8..].iter().any(|b| *b != 0) {
        return Err(ItemError::Malformed("a number does not fit 64 bits"));
    }
    let mut low = [0u8; 8];
    low.copy_from_slice(&bytes[..8]);
    Ok(u64::from_le_bytes(low))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ItemError> {
        if n > self.0.len() {
            return Err(ItemError::Malformed("truncated"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u64(&mut self) -> Result<u64, ItemError> {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(bytes))
    }

    fn optional(&mut self) -> Result<Option<[u8; 32]>, ItemError> {
        match self.take(1)?[0] {
            0 => Ok(None),
            1 => {
                let mut out = [0u8; 32];
                out.copy_from_slice(self.take(32)?);
                Ok(Some(out))
            }
            _ => Err(ItemError::Malformed("a presence byte is not 0 or 1")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wallet::Wallet;

    const TEST_WALLET: &[u8] = include_bytes!("../testdata/test-wallet.json");

    fn signed(wallet: &Wallet, tags: &[Tag], data: &[u8]) -> Vec<u8> {
        let fields = ItemFields::new(wallet.owner(), tags, None, None).unwrap();
        let signature = wallet.sign(&fields.signature_data(&blob(data))).unwrap();
        let mut item = fields.header(&signature).unwrap();
        item.extend_from_slice(data);
        item
    }

    #[test]
    fn an_item_round_trips_and_verifies() {
        let wallet = Wallet::from_jwk(TEST_WALLET).unwrap();
        let tags = vec![
            Tag::new("App-Name", "Rustdrive"),
            Tag::new("Encrypted", "true"),
        ];
        let item = signed(&wallet, &tags, b"ciphertext");
        let parsed = parse(&item).unwrap();
        assert_eq!(parsed.tags, tags);
        assert_eq!(parsed.data, b"ciphertext");
        assert_eq!(parsed.owner, wallet.owner());
        assert_eq!(verify(&item).unwrap(), parsed.id());

        let mut tampered = item.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(verify(&tampered), Err(ItemError::Signature));
    }

    #[test]
    fn a_bundle_lists_its_items_in_order() {
        let wallet = Wallet::from_jwk(TEST_WALLET).unwrap();
        let items = [signed(&wallet, &[], b"one"), signed(&wallet, &[], b"two!")];
        let entries: Vec<_> = items
            .iter()
            .map(|i| (i.len() as u64, item_id(parse(i).unwrap().signature).0))
            .collect();
        let mut bundle = bundle_header(&entries);
        assert_eq!(bundle.len(), 32 + 2 * 64);
        for item in &items {
            bundle.extend_from_slice(item);
        }
        let split = split_bundle(&bundle).unwrap();
        assert_eq!(split, [&items[0][..], &items[1][..]]);
        bundle.truncate(bundle.len() - 1);
        assert!(split_bundle(&bundle).is_err());
    }

    #[test]
    fn tags_respect_the_specification_limits() {
        let tag = |n: usize, v: usize| Tag::new("n".repeat(n), "v".repeat(v));
        assert!(encode_tags(&[tag(1024, 2000)]).is_ok());
        assert!(encode_tags(&[tag(1025, 1)]).is_err());
        assert!(encode_tags(&[tag(1, 3073)]).is_err());
        assert!(encode_tags(&[tag(0, 1)]).is_err());
        assert!(encode_tags(&[tag(1, 0)]).is_err());
        assert!(encode_tags(&vec![tag(1, 1); 129]).is_err());
        assert!(
            encode_tags(&[tag(1000, 3000), tag(1, 100)]).is_err(),
            "over 4096 bytes"
        );
        assert_eq!(encode_tags(&[]).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn tags_decode_what_they_encode() {
        let tags = vec![
            Tag::new("Content-Type", "text/html"),
            Tag::new("é", "✓".repeat(100)),
        ];
        let raw = encode_tags(&tags).unwrap();
        assert_eq!(decode_tags(&raw).unwrap(), tags);
        assert!(decode_tags(&raw[..raw.len() - 1]).is_err());
        assert!(parse(&[1, 0]).is_err());
    }
}
