//! The reference vectors (task 1.2): `testdata/vectors.json`, made by arbundles 0.6.23 and
//! arweave-js 1.15.7 (`testdata/make-vectors.cjs`). Every data item is rebuilt byte for byte
//! except its signature, every signature is verified, and the deep hashes, merkle roots, chunk
//! proofs and the layer-1 signature data are recomputed.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rustdrive_application::ports::Tag;
use serde::Deserialize;

use crate::ans104::{self, ItemFields, encode_tags, item_id};
use crate::deep_hash::{Chunk, blob, deep_hash};
use crate::merkle;
use crate::transport::{Layer1Fields, layer1_signature_data};
use crate::wallet::{self, Wallet};

const VECTORS: &str = include_str!("../testdata/vectors.json");
const TEST_WALLET: &[u8] = include_bytes!("../testdata/test-wallet.json");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vectors {
    address: String,
    items: Vec<ItemVector>,
    deep_hashes: Vec<HashVector>,
    merkle: Vec<MerkleVector>,
    transaction: TxVector,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemVector {
    name: String,
    tags: Vec<TagVector>,
    data_len: usize,
    anchor: Option<String>,
    target: Option<String>,
    raw_tags: String,
    signature_data: String,
    id: String,
    binary: String,
}

#[derive(Deserialize)]
struct TagVector {
    name: String,
    value: String,
}

#[derive(Deserialize)]
struct HashVector {
    name: String,
    hash: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MerkleVector {
    size: u64,
    data_root: String,
    chunks: Vec<(u64, u64)>,
    proofs: Vec<ProofVector>,
}

#[derive(Deserialize)]
struct ProofVector {
    offset: u64,
    proof: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TxVector {
    data_size: String,
    data_root: String,
    reward: String,
    last_tx: String,
    tags: Vec<TagVector>,
    signature_data: String,
    signature: String,
    id: String,
}

fn vectors() -> Vectors {
    serde_json::from_str(VECTORS).unwrap()
}

fn b64(text: &str) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(text).unwrap()
}

/// Byte `i` is `i % 251`, as in make-vectors.cjs.
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

fn tags(tags: &[TagVector]) -> Vec<Tag> {
    tags.iter().map(|t| Tag::new(&t.name, &t.value)).collect()
}

fn bytes32(bytes: &[u8]) -> [u8; 32] {
    bytes.try_into().unwrap()
}

#[test]
fn the_wallet_address_matches_arweave_js() {
    let wallet = Wallet::from_jwk(TEST_WALLET).unwrap();
    assert_eq!(wallet.address(), vectors().address);
}

#[test]
fn arbundles_items_are_rebuilt_byte_for_byte_and_verify() {
    let wallet = Wallet::from_jwk(TEST_WALLET).unwrap();
    for case in vectors().items {
        let binary = STANDARD.decode(&case.binary).unwrap();
        let parsed = ans104::parse(&binary).unwrap();
        let name = &case.name;
        assert_eq!(parsed.id().as_str(), case.id, "{name}");
        assert_eq!(parsed.data, pattern(case.data_len), "{name}");
        let tags = tags(&case.tags);
        assert_eq!(parsed.tags, tags, "{name}");
        assert_eq!(hex(&encode_tags(&tags).unwrap()), case.raw_tags, "{name}");

        let target = case.target.as_deref().map(|t| bytes32(&b64(t)));
        let anchor = case.anchor.as_deref().map(|a| bytes32(a.as_bytes()));
        let fields = ItemFields::new(wallet.owner(), &tags, target, anchor).unwrap();
        let message = fields.signature_data(&blob(&pattern(case.data_len)));
        assert_eq!(message.to_vec(), b64(&case.signature_data), "{name}");
        assert!(
            wallet::verify(wallet.owner(), &message, parsed.signature),
            "{name}"
        );

        let mut rebuilt = fields.header(parsed.signature).unwrap();
        rebuilt.extend_from_slice(&pattern(case.data_len));
        assert_eq!(rebuilt, binary, "{name}");
        assert_eq!(ans104::verify(&binary).unwrap().as_str(), case.id, "{name}");
    }
}

#[test]
fn deep_hashes_match_arbundles() {
    let a = b"a".to_vec();
    let nested_data = pattern(1000);
    for case in vectors().deep_hashes {
        let chunk = match case.name.as_str() {
            "empty-blob" => Chunk::Blob(b""),
            "blob" => Chunk::Blob(b"rustdrive"),
            "empty-list" => Chunk::List(Vec::new()),
            "nested" => Chunk::List(vec![
                Chunk::Blob(&a),
                Chunk::List(vec![Chunk::Blob(b"b"), Chunk::Blob(b"cd")]),
                Chunk::List(Vec::new()),
                Chunk::Blob(&nested_data),
            ]),
            other => panic!("unknown case {other}"),
        };
        assert_eq!(deep_hash(&chunk).to_vec(), b64(&case.hash), "{}", case.name);
    }
}

fn tree_of(data: &[u8]) -> (Vec<(u64, u64)>, merkle::Tree) {
    let ranges = merkle::chunk_ranges(data.len() as u64);
    let hashes: Vec<_> = ranges
        .iter()
        .map(|(s, e)| {
            let chunk = &data[usize::try_from(*s).unwrap()..usize::try_from(*e).unwrap()];
            (merkle::sha256(&[chunk]), *e)
        })
        .collect();
    (ranges, merkle::build(&hashes))
}

#[test]
fn merkle_roots_and_proofs_match_arweave_js() {
    for case in vectors().merkle {
        let (ranges, tree) = tree_of(&pattern(usize::try_from(case.size).unwrap()));
        let size = case.size;
        assert_eq!(URL_SAFE_NO_PAD.encode(tree.root), case.data_root, "{size}");
        // arweave-js drops the empty chunk a size on a 256 KiB boundary ends with.
        let uploaded: Vec<_> = ranges.iter().filter(|(s, e)| s != e).copied().collect();
        assert_eq!(uploaded, case.chunks, "{size}");
        for (proof, expected) in tree.proofs.iter().zip(&case.proofs) {
            assert_eq!(proof.offset, expected.offset, "{size}");
            assert_eq!(proof.path, b64(&expected.proof), "{size}");
        }
    }
}

#[test]
fn the_layer1_signature_data_matches_arweave_js() {
    let wallet = Wallet::from_jwk(TEST_WALLET).unwrap();
    let tx = vectors().transaction;
    let (_, tree) = tree_of(&pattern(300_000));
    assert_eq!(URL_SAFE_NO_PAD.encode(tree.root), tx.data_root);
    let tag_pairs: Vec<(&str, &str)> = tx
        .tags
        .iter()
        .map(|t| (t.name.as_str(), t.value.as_str()))
        .collect();
    let message = layer1_signature_data(&Layer1Fields {
        owner: wallet.owner(),
        reward: &tx.reward,
        last_tx: &b64(&tx.last_tx),
        tags: &tag_pairs,
        data_size: tx.data_size.parse().unwrap(),
        data_root: &tree.root,
    });
    assert_eq!(message.to_vec(), b64(&tx.signature_data));
    let signature = b64(&tx.signature);
    assert!(wallet::verify(wallet.owner(), &message, &signature));
    assert_eq!(item_id(&signature).1.as_str(), tx.id);
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}
