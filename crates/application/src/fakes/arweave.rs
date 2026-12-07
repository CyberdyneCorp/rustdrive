use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use futures::TryStreamExt;
use rustdrive_domain::{ArweaveId, Winston};
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::ports::arweave::{
    ArweavePort, DataItem, ItemData, ItemPage, ItemQuery, ItemRef, ItemStatus, ManifestOptions,
    SiteItem, SiteSubmission, Submission, Tag,
};

/// The installation wallet's address the fake signs as.
pub const FAKE_WALLET: &str = "fake-wallet-address-0000000000000000000000";

/// An in-memory Arweave: items are "signed" by [`FAKE_WALLET`], stored with their data and
/// tags, and found by `query`. Prices are [`FakeArweave::set_price_per_byte`] winston a byte
/// (1 by default). A submission stays `Pending` until [`FakeArweave::confirm`] gives it
/// confirmations, scripted like arlocal's `/mine`. [`FakeArweave::go_down`] makes every call
/// `unavailable`, as an unreachable gateway would.
#[derive(Debug)]
pub struct FakeArweave {
    state: Mutex<ArweaveState>,
}

impl Default for FakeArweave {
    fn default() -> Self {
        Self {
            state: Mutex::new(ArweaveState {
                price_per_byte: 1,
                ..ArweaveState::default()
            }),
        }
    }
}

#[derive(Debug, Default)]
struct ArweaveState {
    price_per_byte: u64,
    items: BTreeMap<ArweaveId, StoredItem>,
    /// Insertion order, newest last, for `query`.
    order: Vec<ArweaveId>,
    confirmations: BTreeMap<ArweaveId, u32>,
    submissions: Vec<Submission>,
    counter: u64,
    down: bool,
}

/// An item the fake received: its tags, data and owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredItem {
    pub id: ArweaveId,
    pub tags: Vec<Tag>,
    pub data: Bytes,
    pub owner: String,
}

impl FakeArweave {
    pub fn set_price_per_byte(&self, winston: u64) {
        self.lock().price_per_byte = winston;
    }

    /// Gives every item of `submission` (and its bundle) `confirmations`.
    pub fn confirm(&self, submission: &Submission, confirmations: u32) {
        let mut state = self.lock();
        let ids = submission.item_ids.iter().chain(&submission.bundle_tx);
        for id in ids {
            state.confirmations.insert(id.clone(), confirmations);
        }
    }

    pub fn go_down(&self) {
        self.lock().down = true;
    }

    pub fn come_back(&self) {
        self.lock().down = false;
    }

    /// Every item received, oldest first.
    pub fn items(&self) -> Vec<StoredItem> {
        let state = self.lock();
        state
            .order
            .iter()
            .map(|id| state.items[id].clone())
            .collect()
    }

    /// Every submission, oldest first.
    pub fn submissions(&self) -> Vec<Submission> {
        self.lock().submissions.clone()
    }

    /// Removes an item, as if the gateway lost it (verification's `missing` case).
    pub fn forget(&self, id: &ArweaveId) {
        let mut state = self.lock();
        state.items.remove(id);
        state.order.retain(|i| i != id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ArweaveState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn up(&self) -> Result<std::sync::MutexGuard<'_, ArweaveState>, AppError> {
        let state = self.lock();
        if state.down {
            return Err(AppError::unavailable("the Arweave gateway is unreachable"));
        }
        Ok(state)
    }

    fn store(&self, tags: Vec<Tag>, data: Bytes) -> Result<ArweaveId, AppError> {
        let mut state = self.up()?;
        state.counter += 1;
        let id = fake_id(&format!("item-{}", state.counter));
        let item = StoredItem {
            id: id.clone(),
            tags,
            data,
            owner: FAKE_WALLET.to_owned(),
        };
        state.items.insert(id.clone(), item);
        state.order.push(id.clone());
        Ok(id)
    }

    fn record(&self, item_ids: Vec<ArweaveId>) -> Result<Submission, AppError> {
        let mut state = self.up()?;
        state.counter += 1;
        let submission = Submission {
            item_ids,
            bundle_tx: Some(fake_id(&format!("bundle-{}", state.counter))),
        };
        state.submissions.push(submission.clone());
        Ok(submission)
    }
}

fn fake_id(seed: &str) -> ArweaveId {
    let text = URL_SAFE_NO_PAD.encode(Sha256::digest(seed.as_bytes()));
    ArweaveId::parse(text).unwrap_or_else(|e| panic!("a SHA-256 in base64url is an ID: {e}"))
}

async fn read(data: &ItemData) -> Result<Bytes, AppError> {
    let stream = match data {
        ItemData::Bytes(bytes) => return Ok(bytes.clone()),
        ItemData::Ciphertext(source) => source.open().await?.into_stream(),
        ItemData::Plaintext(source) => source.open().await?,
    };
    let chunks: Vec<Bytes> = stream.try_collect().await.map_err(AppError::from)?;
    Ok(Bytes::from(chunks.concat()))
}

/// The `arweave/paths` manifest of `paths`, as the adapter builds it (decision C19).
fn manifest(paths: &[(String, ArweaveId)], options: &ManifestOptions) -> Bytes {
    let entries: serde_json::Map<String, serde_json::Value> = paths
        .iter()
        .map(|(path, id)| (path.clone(), serde_json::json!({ "id": id.as_str() })))
        .collect();
    let index = options.index.as_str();
    let mut value = serde_json::json!({
        "manifest": "arweave/paths",
        "version": "0.2.0",
        "index": { "path": index },
        "paths": entries,
    });
    let fallback = paths.iter().find(|(p, _)| p == index).map(|(_, id)| id);
    // `submit_site` refuses an index outside the files, as the adapter does.
    if let (true, Some(id)) = (options.fallback, fallback) {
        value["fallback"] = serde_json::json!({ "id": id.as_str() });
    }
    Bytes::from(value.to_string())
}

fn has_tags(item: &StoredItem, wanted: &[Tag]) -> bool {
    wanted.iter().all(|t| item.tags.contains(t))
}

#[async_trait]
impl ArweavePort for FakeArweave {
    async fn price(&self, bytes: u64) -> Result<Winston, AppError> {
        let per_byte = self.up()?.price_per_byte;
        Ok(Winston::new(bytes.saturating_mul(per_byte)))
    }

    async fn submit(&self, items: Vec<DataItem>) -> Result<Submission, AppError> {
        let mut ids = Vec::with_capacity(items.len());
        for item in items {
            let data = read(&item.data).await?;
            ids.push(self.store(item.tags, data)?);
        }
        self.record(ids)
    }

    async fn submit_site(
        &self,
        files: Vec<SiteItem>,
        options: ManifestOptions,
    ) -> Result<SiteSubmission, AppError> {
        if !files.iter().any(|f| f.path == options.index) {
            return Err(AppError::invalid(
                "the site's index is not one of its files",
            ));
        }
        let mut ids = Vec::with_capacity(files.len() + 1);
        let mut paths = Vec::with_capacity(files.len());
        for file in files {
            let data = read(&file.item.data).await?;
            let id = self.store(file.item.tags, data)?;
            paths.push((file.path.as_str().to_owned(), id.clone()));
            ids.push(id);
        }
        let manifest_tags = vec![Tag::new(
            "Content-Type",
            "application/x.arweave-manifest+json",
        )];
        let manifest_id = self.store(manifest_tags, manifest(&paths, &options))?;
        ids.push(manifest_id.clone());
        let files = self.record(ids)?;
        Ok(SiteSubmission { files, manifest_id })
    }

    async fn status(&self, submission: &Submission) -> Result<ItemStatus, AppError> {
        let state = self.up()?;
        let id = submission
            .bundle_tx
            .as_ref()
            .or_else(|| submission.item_ids.first());
        let Some(id) = id else {
            return Ok(ItemStatus::NotFound);
        };
        Ok(match state.confirmations.get(id) {
            Some(&confirmations) if confirmations > 0 => ItemStatus::Confirmed { confirmations },
            _ if state.submissions.iter().any(|s| s == submission) => ItemStatus::Pending,
            _ => ItemStatus::NotFound,
        })
    }

    async fn fetch_item(&self, id: &ArweaveId) -> Result<Bytes, AppError> {
        let state = self.up()?;
        let item = state.items.get(id).ok_or_else(AppError::not_found)?;
        Ok(item.data.clone())
    }

    async fn query(&self, query: &ItemQuery) -> Result<ItemPage, AppError> {
        let state = self.up()?;
        let items = state
            .order
            .iter()
            .rev()
            .map(|id| &state.items[id])
            .filter(|item| item.owner == query.owner && has_tags(item, &query.tags))
            .map(|item| ItemRef {
                id: item.id.clone(),
                tags: item.tags.clone(),
            })
            .collect();
        Ok(ItemPage { items, next: None })
    }

    fn wallet_address(&self) -> Option<String> {
        Some(FAKE_WALLET.to_owned())
    }
}
