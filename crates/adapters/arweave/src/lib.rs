//! Arweave adapter (phase 6, decisions C9, C10, C11, C14 and C19): [`ArweaveAdapter`]
//! implements `ArweavePort`.
//!
//! - [`ans104`]: data items and bundles (signature type 1, owner, target, anchor, Avro tags),
//!   checked against vectors made by arbundles (task 1.2).
//! - [`deep_hash`]: the deep hash (SHA-384) a data item's signature covers.
//! - [`wallet`]: the installation wallet (`arweave.wallet_file`, an Arweave JWK), RSA-PSS
//!   signing and the address; read only by the `worker` role, never logged.
//! - [`merkle`]: the layer-1 data root and chunk proofs.
//! - `transport`: `direct` (one ANS-104 bundle as a layer-1 transaction, `POST /tx` and
//!   256 KiB `POST /chunk` calls; arlocal) and `bundler` (Turbo-compatible `POST /tx`).
//! - `gateway`: `price`, `status`, `fetch_item` and the GraphQL `query`.
//! - [`manifest`]: the `arweave/paths` 0.2.0 path manifest of an Arweave site.
//!
//! Every request goes through the `EgressClient` with an allowlist of exactly the hosts of
//! `arweave.gateway_url` and `arweave.bundler_url` (C9c), with `send_stream` and per-call
//! limits. Items carry stored ciphertext, small JSON proofs, or published site files only:
//! this crate never decrypts anything (C27).

pub mod ans104;
pub mod deep_hash;
mod gateway;
mod http;
pub mod items;
pub mod manifest;
pub mod merkle;
mod transport;
pub mod wallet;

#[cfg(test)]
mod vectors_tests;

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_application::error::AppError;
use rustdrive_application::ports::{
    ArweavePort, DataItem, EgressClient, ItemData, ItemPage, ItemQuery, ItemStatus,
    ManifestOptions, SiteItem, SiteSubmission, Submission,
};
use rustdrive_domain::{ArweaveId, Winston};

pub use http::InvalidUrl;

use crate::gateway::Gateway;
use crate::http::Http;
use crate::items::SignedItem;
use crate::wallet::Wallet;

/// How items reach Arweave (`arweave.mode` other than `off`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    /// One bundle per submission, as a layer-1 transaction to the gateway (arlocal).
    Direct,
    /// Each item streamed to this Turbo-compatible bundler.
    Bundler { url: String },
}

/// What the adapter needs from `arweave.*`.
#[derive(Debug)]
pub struct ArweaveSettings {
    pub gateway_url: String,
    pub transport: Transport,
    /// The installation wallet: workers only. Without it `submit` answers `unavailable`.
    pub wallet: Option<Wallet>,
    /// `arweave.wallet_address`, used when this node holds no wallet.
    pub wallet_address: Option<String>,
}

/// The `ArweavePort` adapter.
#[derive(Debug)]
pub struct ArweaveAdapter {
    gateway: Gateway,
    http: Http,
    transport: Transport,
    wallet: Option<Arc<Wallet>>,
    address: Option<String>,
}

impl ArweaveAdapter {
    /// An adapter sending through `egress`, allowed to reach only the gateway and bundler.
    pub fn new(
        settings: ArweaveSettings,
        egress: Arc<dyn EgressClient>,
    ) -> Result<Self, InvalidUrl> {
        let mut urls = vec![settings.gateway_url.as_str()];
        if let Transport::Bundler { url } = &settings.transport {
            urls.push(url);
        }
        let http = Http::new(egress, &urls)?;
        let address = settings
            .wallet
            .as_ref()
            .map(|w| w.address().to_owned())
            .or(settings.wallet_address);
        Ok(Self {
            gateway: Gateway::new(http.clone(), &settings.gateway_url),
            http,
            transport: settings.transport,
            wallet: settings.wallet.map(Arc::new),
            address,
        })
    }

    fn wallet(&self) -> Result<&Wallet, AppError> {
        self.wallet
            .as_deref()
            .ok_or_else(|| AppError::unavailable("this node holds no Arweave wallet"))
    }

    async fn sign_all(&self, items: Vec<DataItem>) -> Result<Vec<SignedItem>, AppError> {
        let wallet = self.wallet()?;
        let mut signed = Vec::with_capacity(items.len());
        for item in items {
            signed.push(items::sign(wallet, item).await?);
        }
        Ok(signed)
    }

    async fn send(&self, items: &[SignedItem]) -> Result<Submission, AppError> {
        if items.is_empty() {
            return Err(AppError::invalid("a submission needs at least one item"));
        }
        let bundle_tx = match &self.transport {
            Transport::Direct => {
                Some(transport::submit_direct(&self.gateway, self.wallet()?, items).await?)
            }
            Transport::Bundler { url } => {
                transport::submit_to_bundler(&self.http, url, items).await?;
                None
            }
        };
        Ok(Submission {
            item_ids: items.iter().map(|i| i.id.clone()).collect(),
            bundle_tx,
        })
    }
}

#[async_trait]
impl ArweavePort for ArweaveAdapter {
    async fn price(&self, bytes: u64) -> Result<Winston, AppError> {
        self.gateway.price(bytes).await
    }

    async fn submit(&self, items: Vec<DataItem>) -> Result<Submission, AppError> {
        let signed = self.sign_all(items).await?;
        self.send(&signed).await
    }

    async fn submit_site(
        &self,
        files: Vec<SiteItem>,
        options: ManifestOptions,
    ) -> Result<SiteSubmission, AppError> {
        let paths: Vec<_> = files.iter().map(|f| f.path.clone()).collect();
        let mut signed = self
            .sign_all(files.into_iter().map(|f| f.item).collect())
            .await?;
        let entries: Vec<_> = paths
            .into_iter()
            .zip(signed.iter().map(|s| s.id.clone()))
            .collect();
        let manifest = DataItem {
            tags: manifest::tags(),
            data: ItemData::Bytes(Bytes::from(manifest::build(&entries, &options)?)),
        };
        let manifest = items::sign(self.wallet()?, manifest).await?;
        let manifest_id = manifest.id.clone();
        signed.push(manifest);
        let mut submission = self.send(&signed).await?;
        submission.item_ids.pop();
        Ok(SiteSubmission {
            files: submission,
            manifest_id,
        })
    }

    async fn status(&self, submission: &Submission) -> Result<ItemStatus, AppError> {
        match (&submission.bundle_tx, submission.item_ids.first()) {
            (Some(tx), _) => self.gateway.tx_status(tx).await,
            (None, Some(item)) => self.gateway.item_status(item).await,
            (None, None) => Err(AppError::invalid("an empty submission has no status")),
        }
    }

    async fn fetch_item(&self, id: &ArweaveId) -> Result<Bytes, AppError> {
        self.gateway.fetch_item(id).await
    }

    async fn query(&self, query: &ItemQuery) -> Result<ItemPage, AppError> {
        self.gateway.query(query).await
    }

    fn wallet_address(&self) -> Option<String> {
        self.address.clone()
    }
}
