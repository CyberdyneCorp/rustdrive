//! `IpfsPort` over the IPFS Cluster REST API (`ipfs.mode = "cluster"`, decision C7): adds and
//! pins go through the cluster, whose pin set is replicated across its peers; IPNS keys and
//! records, reads and the empty directory go through the Kubo peer named by `ipfs.rpc_url`
//! ([`KuboRpc`]), since the cluster does not do them. Reads on that peer may fetch blocks
//! from the other peers: with a replication factor below the peer count it need not hold
//! every pinned CID.
//!
//! Cluster `add` takes Kubo's `cid-version`, `raw-leaves`, `chunker` and `hash` spelled the
//! same, but pins by default: `no-pin=true` keeps adds unpinned, so the caller compares the
//! CID before pinning, as with Kubo.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::StatusCode;
use reqwest::multipart::Form;
use rustdrive_application::AppError;
use rustdrive_application::ports::blob_store::{ByteRange, ByteStream};
use rustdrive_application::ports::kms::KeyMaterial;
use rustdrive_application::ports::{
    AddOptions, DirectoryEntry, IpfsKey, IpfsNodeInfo, IpfsPinStatus, IpfsPort,
};
use rustdrive_application::publishing::CiphertextStream;
use rustdrive_domain::{Cid, IpfsMode, IpnsName};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::kubo::{KuboRpc, KuboSettings, parse_cid};
use crate::{multipart, rpc};

const ADD_QUERY: [(&str, &str); 6] = [
    ("cid-version", "1"),
    ("raw-leaves", "true"),
    ("chunker", "size-262144"),
    ("hash", "sha2-256"),
    ("no-pin", "true"),
    ("stream-channels", "true"),
];

/// Where the cluster and its Kubo peer are.
#[derive(Clone)]
pub struct ClusterSettings {
    /// The REST API base URL (`ipfs.cluster_url`).
    pub cluster_url: String,
    /// `user:password` (basic auth) or a bearer token (`ipfs.cluster_token`).
    pub token: Option<String>,
    /// The Kubo peer, for IPNS and reads.
    pub kubo: KuboSettings,
}

impl std::fmt::Debug for ClusterSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterSettings")
            .field("cluster_url", &self.cluster_url)
            .field("kubo", &self.kubo)
            .finish_non_exhaustive()
    }
}

/// `IpfsPort` on an IPFS Cluster.
#[derive(Clone)]
pub struct ClusterIpfs {
    http: reqwest::Client,
    base: String,
    authorization: Option<Zeroizing<String>>,
    kubo: KuboRpc,
}

impl std::fmt::Debug for ClusterIpfs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterIpfs")
            .field("base", &self.base)
            .field("kubo", &self.kubo)
            .finish_non_exhaustive()
    }
}

/// One `add` event: a file or a directory, as it finished.
#[derive(Deserialize)]
struct Added {
    #[serde(default)]
    name: String,
    cid: String,
}

#[derive(Deserialize)]
struct PinInfo {
    #[serde(default)]
    peer_map: BTreeMap<String, PeerStatus>,
}

#[derive(Deserialize)]
struct PeerStatus {
    status: String,
}

#[derive(Deserialize)]
struct Identity {
    id: String,
    version: String,
}

impl ClusterIpfs {
    pub fn new(settings: &ClusterSettings) -> Result<Self, AppError> {
        Ok(Self {
            http: rpc::client(settings.kubo.timeout)?,
            base: rpc::base_url(&settings.cluster_url)?,
            authorization: settings.token.as_deref().map(authorization),
            // The peer need not hold every pin (replication below the peer count).
            kubo: KuboRpc::new(&settings.kubo)?.with_network_reads(),
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method, format!("{}{path}", self.base));
        match &self.authorization {
            Some(value) => request.header(reqwest::header::AUTHORIZATION, value.as_str()),
            None => request,
        }
    }

    async fn add_form(&self, form: Form, wrap: bool) -> Result<Cid, AppError> {
        let request = self
            .request(reqwest::Method::POST, "/add")
            .query(&ADD_QUERY)
            .query(&[("wrap-with-directory", wrap)])
            .multipart(form);
        let added: Added = rpc::read_last_line(rpc::send_ok(request).await?).await?;
        rpc::check_wrapped_root(wrap, &added.name)?;
        parse_cid(added.cid)
    }
}

/// The `Authorization` value: basic auth for `user:password`, else a bearer token.
fn authorization(token: &str) -> Zeroizing<String> {
    if token.contains(':') {
        let encoded = Zeroizing::new(STANDARD.encode(token));
        Zeroizing::new(format!("Basic {}", encoded.as_str()))
    } else {
        Zeroizing::new(format!("Bearer {token}"))
    }
}

/// The cluster-wide state of one pin from its peers' statuses (peers not allocated to the
/// pin report `remote` and do not count). A pin a peer failed (`pin_error`) is retried by the
/// cluster's recovery, so it is still pinning: callers bound how long they poll (see
/// `IpfsPinStatus::Pinning`).
fn pin_status(info: &PinInfo) -> IpfsPinStatus {
    let statuses: Vec<&str> = info
        .peer_map
        .values()
        .map(|p| p.status.as_str())
        .filter(|s| *s != "remote")
        .collect();
    let pinning = ["pinning", "pin_queued", "pin_error"];
    if statuses.iter().any(|s| pinning.contains(s)) {
        IpfsPinStatus::Pinning
    } else if statuses.contains(&"pinned") {
        IpfsPinStatus::Pinned
    } else {
        IpfsPinStatus::NotPinned
    }
}

#[async_trait]
impl IpfsPort for ClusterIpfs {
    async fn add(&self, content: CiphertextStream, _options: AddOptions) -> Result<Cid, AppError> {
        let len = content.len();
        let form = multipart::file(content.into_stream(), len)?;
        self.add_form(form, false).await
    }

    async fn add_directory(&self, entries: Vec<DirectoryEntry>) -> Result<Cid, AppError> {
        if entries.is_empty() {
            return self.kubo.empty_directory().await;
        }
        self.add_form(multipart::directory(entries)?, true).await
    }

    async fn pin(&self, cid: &Cid) -> Result<(), AppError> {
        let path = format!("/pins/{cid}");
        rpc::send_ok(self.request(reqwest::Method::POST, &path)).await?;
        Ok(())
    }

    async fn unpin(&self, cid: &Cid) -> Result<(), AppError> {
        let path = format!("/pins/{cid}");
        match rpc::send(self.request(reqwest::Method::DELETE, &path)).await? {
            Ok(_) => Ok(()),
            Err(err) if err.status == StatusCode::NOT_FOUND => Ok(()),
            Err(err) => Err(err.into_app()),
        }
    }

    async fn pin_status(&self, cid: &Cid) -> Result<IpfsPinStatus, AppError> {
        let path = format!("/pins/{cid}");
        let response = rpc::send_ok(self.request(reqwest::Method::GET, &path)).await?;
        let info: PinInfo = rpc::read_json(response).await?;
        Ok(pin_status(&info))
    }

    async fn cat_range(&self, cid: &Cid, range: ByteRange) -> Result<ByteStream, AppError> {
        self.kubo.cat(cid, range).await
    }

    async fn import_key(&self, name: &str, key: &KeyMaterial) -> Result<IpnsName, AppError> {
        self.kubo.key_import(name, key).await
    }

    async fn remove_key(&self, name: &str) -> Result<(), AppError> {
        self.kubo.key_rm(name).await
    }

    async fn list_keys(&self) -> Result<Vec<IpfsKey>, AppError> {
        self.kubo.key_list().await
    }

    async fn name_publish(
        &self,
        key: &str,
        cid: &Cid,
        lifetime: Duration,
    ) -> Result<IpnsName, AppError> {
        self.kubo.name_publish(key, cid, lifetime).await
    }

    /// Ready when the cluster answers and so does the Kubo peer IPNS goes through.
    async fn readiness(&self) -> Result<IpfsNodeInfo, AppError> {
        let response = rpc::send_ok(self.request(reqwest::Method::GET, "/id")).await?;
        let identity: Identity = rpc::read_json(response).await?;
        self.kubo.identity().await?;
        Ok(IpfsNodeInfo {
            mode: IpfsMode::Cluster,
            peer_id: identity.id,
            version: identity.version,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(statuses: &[&str]) -> PinInfo {
        let peer_map = statuses
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let status = PeerStatus {
                    status: (*s).to_owned(),
                };
                (format!("peer{i}"), status)
            })
            .collect();
        PinInfo { peer_map }
    }

    #[test]
    fn the_pin_state_comes_from_the_allocated_peers() {
        assert_eq!(
            pin_status(&info(&["pinned", "remote"])),
            IpfsPinStatus::Pinned
        );
        assert_eq!(
            pin_status(&info(&["pinned", "pin_queued"])),
            IpfsPinStatus::Pinning
        );
        assert_eq!(pin_status(&info(&["pin_error"])), IpfsPinStatus::Pinning);
        assert_eq!(pin_status(&info(&["unpinned"])), IpfsPinStatus::NotPinned);
        assert_eq!(pin_status(&info(&["remote"])), IpfsPinStatus::NotPinned);
        assert_eq!(pin_status(&info(&[])), IpfsPinStatus::NotPinned);
    }

    #[test]
    fn tokens_with_a_colon_are_basic_credentials() {
        assert_eq!(authorization("u:p").as_str(), "Basic dTpw");
        assert_eq!(authorization("jwt").as_str(), "Bearer jwt");
    }
}
