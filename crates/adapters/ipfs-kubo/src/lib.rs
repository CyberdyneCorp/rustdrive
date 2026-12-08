//! IPFS adapters (phase 6, decisions C5, C7 and C9).
//!
//! - [`kubo`]: `IpfsPort` over the Kubo RPC (`ipfs.mode = "sidecar"`): `add` with
//!   `cid-version=1&raw-leaves=true` and nothing pinned, wrapped directories, `pin/add`,
//!   `pin/rm`, `pin/ls`, `cat` with a range, `key/import`, `key/rm`, `key/list` and
//!   `name/publish`. Bodies are streamed multipart; NDJSON `add` answers are read to their
//!   last object in constant memory, under a cap.
//! - [`cluster`]: `IpfsPort` over the IPFS Cluster REST API for adds and pins
//!   (`ipfs.mode = "cluster"`), with IPNS and reads through the Kubo peer named by
//!   `ipfs.rpc_url`.
//! - [`remote`]: `RemotePinningPort` over the Pinning Service API, always through the
//!   `EgressClient` with the tenant's allowlist.
//! - [`unconfigured`]: the port of a node with IPFS enabled but no endpoint (api nodes).
//!
//! Kubo and Cluster are operator infrastructure outside the egress guard (C9a): their own
//! `reqwest` client with `no_proxy()`, no redirects, `ipfs.timeout_seconds` per call and URLs
//! from configuration only. Pins and adds take a `CiphertextStream`, never plaintext; site
//! directories arrive as `DirectoryEntry` values built by `usecases/sites/build.rs` only.

pub mod cluster;
mod keys;
pub mod kubo;
mod multipart;
pub mod remote;
mod rpc;
pub mod unconfigured;

pub use cluster::{ClusterIpfs, ClusterSettings};
pub use kubo::{KuboIpfs, KuboRpc, KuboSettings};
pub use remote::RemotePinningClient;
pub use unconfigured::NoIpfsEndpoint;
