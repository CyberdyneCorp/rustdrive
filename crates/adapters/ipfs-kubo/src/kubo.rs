//! `IpfsPort` over the Kubo RPC (`ipfs.mode = "sidecar"`, decision C7).
//!
//! [`KuboRpc`] is the RPC client the Cluster adapter also uses for what IPFS Cluster does not
//! do (IPNS keys and records, reads, the empty directory). Every call is a `POST` under
//! `/api/v0`. Reads and pins run with `offline=true`: the content is on this node, and a
//! missing block must fail at once instead of being searched for on the network until the
//! deadline.

use std::time::Duration;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::multipart::{Form, Part};
use rustdrive_application::AppError;
use rustdrive_application::ports::blob_store::{BlobError, ByteRange, ByteStream};
use rustdrive_application::ports::kms::KeyMaterial;
use rustdrive_application::ports::{
    AddOptions, DirectoryEntry, IpfsKey, IpfsNodeInfo, IpfsPinStatus, IpfsPort,
};
use rustdrive_application::publishing::CiphertextStream;
use rustdrive_domain::{Cid, IpfsMode, IpnsName};
use serde::Deserialize;

use crate::rpc::{self, NodeError};
use crate::{keys, multipart};

/// The parameters of every `add`: Kubo's `ipfs add --cid-version=1 --raw-leaves` with the
/// default chunker and balanced layout, nothing pinned.
const ADD_QUERY: [(&str, &str); 6] = [
    ("cid-version", "1"),
    ("raw-leaves", "true"),
    ("chunker", "size-262144"),
    ("pin", "false"),
    ("progress", "false"),
    ("hash", "sha2-256"),
];

/// The empty UnixFS directory as a dag-pb node (`Data` = UnixFS `Directory`).
const EMPTY_DIRECTORY: &[u8] = &[0x0a, 0x02, 0x08, 0x01];

/// Where a Kubo node is.
#[derive(Debug, Clone)]
pub struct KuboSettings {
    /// The RPC base URL (`ipfs.rpc_url`).
    pub rpc_url: String,
    /// Deadline of one call (`ipfs.timeout_seconds`).
    pub timeout: Duration,
}

/// The Kubo RPC client.
#[derive(Debug, Clone)]
pub struct KuboRpc {
    http: reqwest::Client,
    base: String,
}

#[derive(Deserialize)]
struct Added {
    #[serde(rename = "Hash")]
    hash: String,
}

#[derive(Deserialize)]
struct DagPut {
    #[serde(rename = "Cid")]
    cid: Link,
}

#[derive(Deserialize)]
struct Link {
    #[serde(rename = "/")]
    cid: String,
}

#[derive(Deserialize)]
struct KeyEntry {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Id")]
    id: String,
}

#[derive(Deserialize)]
struct KeyList {
    #[serde(rename = "Keys", default)]
    keys: Vec<KeyEntry>,
}

#[derive(Deserialize)]
struct Published {
    #[serde(rename = "Name")]
    name: String,
}

#[derive(Deserialize)]
struct Identity {
    #[serde(rename = "ID")]
    id: String,
}

#[derive(Deserialize)]
struct Version {
    #[serde(rename = "Version")]
    version: String,
}

impl KuboRpc {
    pub fn new(settings: &KuboSettings) -> Result<Self, AppError> {
        Ok(Self {
            http: rpc::client(settings.timeout)?,
            base: rpc::base_url(&settings.rpc_url)?,
        })
    }

    fn call(&self, command: &str) -> reqwest::RequestBuilder {
        self.http.post(format!("{}/api/v0/{command}", self.base))
    }

    /// Adds one file without pinning it.
    pub async fn add_file(&self, content: ByteStream, len: u64) -> Result<Cid, AppError> {
        let form = multipart::file(content, len)?;
        self.add(form, false).await
    }

    /// Adds files as one wrapped directory without pinning it; no files is the empty
    /// directory.
    pub async fn add_directory(&self, entries: Vec<DirectoryEntry>) -> Result<Cid, AppError> {
        if entries.is_empty() {
            return self.empty_directory().await;
        }
        self.add(multipart::directory(entries)?, true).await
    }

    async fn add(&self, form: Form, wrap: bool) -> Result<Cid, AppError> {
        let request = self
            .call("add")
            .query(&ADD_QUERY)
            .query(&[("wrap-with-directory", wrap)])
            .multipart(form);
        let added: Added = rpc::read_last_line(rpc::send_ok(request).await?).await?;
        parse_cid(added.hash)
    }

    /// Stores the empty directory (unpublish points IPNS names at it, decision C18).
    pub async fn empty_directory(&self) -> Result<Cid, AppError> {
        let part = Part::bytes(EMPTY_DIRECTORY).file_name("empty");
        let request = self
            .call("dag/put")
            .query(&[("store-codec", "dag-pb"), ("input-codec", "dag-pb")])
            .query(&[("pin", "false")])
            .multipart(Form::new().part("file", part));
        let put: DagPut = rpc::read_json(rpc::send_ok(request).await?).await?;
        parse_cid(put.cid.cid)
    }

    pub async fn pin_add(&self, cid: &Cid) -> Result<(), AppError> {
        let request = self
            .call("pin/add")
            .query(&[("arg", cid.as_str()), ("recursive", "true")])
            .query(&[("offline", "true")]);
        match rpc::send(request).await? {
            Ok(_) => Ok(()),
            Err(err) if is_missing_block(&err) => {
                Err(AppError::unavailable("the content is not on the IPFS node"))
            }
            Err(err) => Err(err.into_app()),
        }
    }

    pub async fn pin_rm(&self, cid: &Cid) -> Result<(), AppError> {
        let request = self.call("pin/rm").query(&[("arg", cid.as_str())]);
        match rpc::send(request).await? {
            Ok(_) => Ok(()),
            Err(err) if err.message.contains("not pinned") => Ok(()),
            Err(err) => Err(err.into_app()),
        }
    }

    pub async fn is_pinned(&self, cid: &Cid) -> Result<bool, AppError> {
        let request = self
            .call("pin/ls")
            .query(&[("arg", cid.as_str()), ("type", "recursive")])
            .query(&[("offline", "true")]);
        match rpc::send(request).await? {
            Ok(_) => Ok(true),
            Err(err) if err.message.contains("not pinned") || is_missing_block(&err) => Ok(false),
            Err(err) => Err(err.into_app()),
        }
    }

    /// Streams `range` of the file behind `cid`, the end clamped to its size.
    pub async fn cat(&self, cid: &Cid, range: ByteRange) -> Result<ByteStream, AppError> {
        let request = self
            .call("cat")
            .query(&[("arg", cid.as_str()), ("offline", "true")])
            .query(&[("offset", range.start), ("length", range.len())]);
        let response = match rpc::send(request).await? {
            Ok(response) => response,
            Err(err) if is_missing_block(&err) => return Err(AppError::not_found()),
            Err(err) => return Err(err.into_app()),
        };
        let mut body = response
            .bytes_stream()
            .map_err(|e| BlobError::Transport(e.to_string()))
            .boxed();
        // Kubo answers an empty body for an offset past the end.
        let first = loop {
            match body.next().await {
                Some(Ok(chunk)) if chunk.is_empty() => {}
                Some(chunk) => break chunk?,
                None => return Err(BlobError::RangeNotSatisfiable.into()),
            }
        };
        Ok(stream::iter([Ok(first)]).chain(body).boxed())
    }

    /// Imports an Ed25519 key; a key of that name that is the same key succeeds.
    pub async fn key_import(&self, name: &str, key: &KeyMaterial) -> Result<IpnsName, AppError> {
        let seed = keys::seed(key.expose())?;
        let expected = keys::ipns_name(&seed)?;
        let pem = keys::pkcs8_pem(&seed);
        let part = Part::bytes(pem.as_bytes().to_vec()).file_name("key.pem");
        let request = self
            .call("key/import")
            .query(&[("arg", name), ("format", "pem-pkcs8-cleartext")])
            .query(&[("ipns-base", "base36")])
            .multipart(Form::new().part("file", part));
        match rpc::send(request).await? {
            Ok(response) => {
                let entry: KeyEntry = rpc::read_json(response).await?;
                parse_ipns(entry.id)
            }
            Err(err) if err.message.contains("already exists") => {
                self.existing_key(name, expected).await
            }
            Err(err) => Err(err.into_app()),
        }
    }

    async fn existing_key(&self, name: &str, expected: IpnsName) -> Result<IpnsName, AppError> {
        let same = self
            .key_list()
            .await?
            .into_iter()
            .any(|k| k.name == name && k.ipns == expected);
        if same {
            Ok(expected)
        } else {
            Err(AppError::conflict("a different key has this name"))
        }
    }

    pub async fn key_rm(&self, name: &str) -> Result<(), AppError> {
        let request = self.call("key/rm").query(&[("arg", name)]);
        match rpc::send(request).await? {
            Ok(_) => Ok(()),
            Err(err) if err.message.contains("no key named") => Ok(()),
            Err(err) => Err(err.into_app()),
        }
    }

    pub async fn key_list(&self) -> Result<Vec<IpfsKey>, AppError> {
        let request = self
            .call("key/list")
            .query(&[("l", "true"), ("ipns-base", "base36")]);
        let list: KeyList = rpc::read_json(rpc::send_ok(request).await?).await?;
        list.keys
            .into_iter()
            .map(|k| {
                Ok(IpfsKey {
                    name: k.name,
                    ipns: parse_ipns(k.id)?,
                })
            })
            .collect()
    }

    pub async fn name_publish(
        &self,
        key: &str,
        cid: &Cid,
        lifetime: Duration,
    ) -> Result<IpnsName, AppError> {
        let path = format!("/ipfs/{cid}");
        let lifetime = format!("{}s", lifetime.as_secs().max(1));
        let request = self
            .call("name/publish")
            .query(&[("arg", path.as_str()), ("key", key)])
            .query(&[("lifetime", lifetime.as_str()), ("ipns-base", "base36")])
            .query(&[("resolve", "false")]);
        let published: Published = rpc::read_json(rpc::send_ok(request).await?).await?;
        parse_ipns(published.name)
    }

    /// The node's peer ID and version.
    pub async fn identity(&self) -> Result<(String, String), AppError> {
        let id: Identity = rpc::read_json(rpc::send_ok(self.call("id")).await?).await?;
        let version: Version = rpc::read_json(rpc::send_ok(self.call("version")).await?).await?;
        Ok((id.id, version.version))
    }
}

fn is_missing_block(err: &NodeError) -> bool {
    err.message.contains("not found locally")
}

pub(crate) fn parse_cid(text: String) -> Result<Cid, AppError> {
    Cid::parse(text).map_err(|_| rpc::nonsense("a CID that is not CIDv1 base32"))
}

fn parse_ipns(text: String) -> Result<IpnsName, AppError> {
    IpnsName::parse(text).map_err(|_| rpc::nonsense("an IPNS name that is not base36"))
}

/// `IpfsPort` on one Kubo node.
#[derive(Debug, Clone)]
pub struct KuboIpfs {
    rpc: KuboRpc,
}

impl KuboIpfs {
    pub fn new(settings: &KuboSettings) -> Result<Self, AppError> {
        Ok(Self {
            rpc: KuboRpc::new(settings)?,
        })
    }
}

#[async_trait]
impl IpfsPort for KuboIpfs {
    async fn add(&self, content: CiphertextStream, _options: AddOptions) -> Result<Cid, AppError> {
        let len = content.len();
        self.rpc.add_file(content.into_stream(), len).await
    }

    async fn add_directory(&self, entries: Vec<DirectoryEntry>) -> Result<Cid, AppError> {
        self.rpc.add_directory(entries).await
    }

    async fn pin(&self, cid: &Cid) -> Result<(), AppError> {
        self.rpc.pin_add(cid).await
    }

    async fn unpin(&self, cid: &Cid) -> Result<(), AppError> {
        self.rpc.pin_rm(cid).await
    }

    async fn pin_status(&self, cid: &Cid) -> Result<IpfsPinStatus, AppError> {
        Ok(if self.rpc.is_pinned(cid).await? {
            IpfsPinStatus::Pinned
        } else {
            IpfsPinStatus::NotPinned
        })
    }

    async fn cat_range(&self, cid: &Cid, range: ByteRange) -> Result<ByteStream, AppError> {
        self.rpc.cat(cid, range).await
    }

    async fn import_key(&self, name: &str, key: &KeyMaterial) -> Result<IpnsName, AppError> {
        self.rpc.key_import(name, key).await
    }

    async fn remove_key(&self, name: &str) -> Result<(), AppError> {
        self.rpc.key_rm(name).await
    }

    async fn list_keys(&self) -> Result<Vec<IpfsKey>, AppError> {
        self.rpc.key_list().await
    }

    async fn name_publish(
        &self,
        key: &str,
        cid: &Cid,
        lifetime: Duration,
    ) -> Result<IpnsName, AppError> {
        self.rpc.name_publish(key, cid, lifetime).await
    }

    async fn readiness(&self) -> Result<IpfsNodeInfo, AppError> {
        let (peer_id, version) = self.rpc.identity().await?;
        Ok(IpfsNodeInfo {
            mode: IpfsMode::Sidecar,
            peer_id,
            version,
        })
    }
}
