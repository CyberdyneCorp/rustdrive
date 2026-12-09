//! Arweave through a bundler or a gateway (phase 6, decisions C9, C10, C11, C14 and C19).
//!
//! The adapter (`crates/adapters/arweave`, W2-ARWEAVE-NODE) builds ANS-104 data items, signs
//! them with the installation wallet (signature type 1, RSA-PSS; tenants never supply a key)
//! and submits them through the configured transport: `bundler` (one streamed item per
//! `POST {bundler_url}/tx`) or `direct` (the items in one ANS-104 bundle posted as a layer-1
//! transaction with chunked uploads to `gateway_url`, as arlocal accepts). Every request goes
//! through the egress guard with an allowlist of exactly the gateway and bundler hosts.
//!
//! Errors are `AppError`s: `unavailable` for a gateway or bundler that cannot be reached
//! (jobs retry; verification reports `unchecked`), `egress_blocked` for a refused target.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{ArweaveId, SitePath, Winston};

use crate::error::AppError;
use crate::publishing::{CiphertextSource, PlaintextSource};

/// One data-item tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub value: String,
}

impl Tag {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }
}

/// Where a data item's bytes come from.
#[derive(Debug, Clone)]
pub enum ItemData {
    /// A small body built in memory: an anchor-only proof or a checkpoint anchor (JSON).
    Bytes(Bytes),
    /// Stored ciphertext (full archives).
    Ciphertext(CiphertextSource),
    /// A published file's plaintext (Arweave site publishes only).
    Plaintext(Arc<dyn PlaintextSource>),
}

impl ItemData {
    /// The data size in bytes.
    pub fn len(&self) -> u64 {
        match self {
            ItemData::Bytes(b) => b.len() as u64,
            ItemData::Ciphertext(c) => c.len(),
            ItemData::Plaintext(p) => p.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A data item to sign and submit.
#[derive(Debug, Clone)]
pub struct DataItem {
    pub tags: Vec<Tag>,
    pub data: ItemData,
}

/// What a submission returned: the signed items' IDs, in the order given, and the layer-1
/// transaction that carries them when the transport knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub item_ids: Vec<ArweaveId>,
    pub bundle_tx: Option<ArweaveId>,
}

/// One file of an Arweave site: its path in the manifest and its item (decision C19).
#[derive(Debug, Clone)]
pub struct SiteItem {
    pub path: SitePath,
    pub item: DataItem,
}

/// The path manifest's options (`arweave/paths` 0.2.0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestOptions {
    /// `index.path`, normally `index.html`.
    pub index: SitePath,
    /// `fallback.id` = the index item: SPA fallback.
    pub fallback: bool,
}

/// A site submission: the files' items and the manifest, all in one submission.
/// `files.item_ids` lists the files' items in the order given, then the manifest's item last
/// (`manifest_id` repeats it), so `status` and anything walking the IDs covers the manifest too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteSubmission {
    pub files: Submission,
    pub manifest_id: ArweaveId,
}

/// How far an item (or its bundle) is confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemStatus {
    /// The gateway does not know it yet.
    NotFound,
    /// Known, not mined.
    Pending,
    /// Mined, with this many confirmations.
    Confirmed { confirmations: u32 },
}

/// A GraphQL query for items by tags and owner, newest first (verification, decision C14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemQuery {
    /// Every tag must match.
    pub tags: Vec<Tag>,
    /// The signer's address; the installation wallet for anchors.
    pub owner: String,
    /// The cursor of the previous page.
    pub after: Option<String>,
}

/// One item a query found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRef {
    pub id: ArweaveId,
    pub tags: Vec<Tag>,
}

/// One page of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemPage {
    pub items: Vec<ItemRef>,
    /// `None` on the last page.
    pub next: Option<String>,
}

#[async_trait]
pub trait ArweavePort: Send + Sync + fmt::Debug {
    /// What storing `bytes` of data costs now (the gateway's `GET /price/{bytes}`), before any
    /// margin.
    async fn price(&self, bytes: u64) -> Result<Winston, AppError>;

    /// Signs `items` with the installation wallet and submits them together.
    async fn submit(&self, items: Vec<DataItem>) -> Result<Submission, AppError>;

    /// Signs the files, builds their path manifest and submits everything together. The index
    /// must be one of the files (else `invalid`); the manifest is the last item.
    async fn submit_site(
        &self,
        files: Vec<SiteItem>,
        manifest: ManifestOptions,
    ) -> Result<SiteSubmission, AppError>;

    /// How far `submission` is confirmed (its bundle, else its first item); `NotFound` for a
    /// submission with neither.
    async fn status(&self, submission: &Submission) -> Result<ItemStatus, AppError>;

    /// The data of a small item (anchors, at most 64 KiB); larger is `payload_too_large`.
    async fn fetch_item(&self, id: &ArweaveId) -> Result<Bytes, AppError>;

    /// Items by tags and owner, through the gateway's GraphQL endpoint. A page lists each item
    /// once, but a gateway may list an item again on a later page: callers that count items
    /// across pages de-duplicate by ID.
    async fn query(&self, query: &ItemQuery) -> Result<ItemPage, AppError>;

    /// The installation wallet's address (`arweave.wallet_address`).
    fn wallet_address(&self) -> Option<String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_data_reports_its_length() {
        let data = ItemData::Bytes(Bytes::from_static(b"{}"));
        assert_eq!(data.len(), 2);
        assert!(!data.is_empty());
        assert_eq!(Tag::new("App-Name", "Rustdrive").value, "Rustdrive");
    }
}
