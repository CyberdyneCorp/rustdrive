//! IPFS adapters (phase 6, decisions C5, C7 and C9). W2-IPFS-NODE implements them; wave 1 is
//! the skeleton with every module present.
//!
//! - [`kubo`]: `IpfsPort` over the Kubo RPC (`/api/v0/add?cid-version=1&raw-leaves=true`,
//!   `pin/add`, `pin/rm`, `pin/ls`, `cat`, `key/import`, `key/rm`, `key/list`,
//!   `name/publish`), streamed multipart bodies, NDJSON progress answers read to their last
//!   object with a capped read.
//! - [`cluster`]: `IpfsPort` over the IPFS Cluster REST API for adds and pins, with IPNS
//!   through the Kubo peer named by `ipfs.rpc_url`.
//! - [`remote`]: `RemotePinningPort` over the Pinning Service API, always through the
//!   `EgressClient` with the tenant's allowlist.
//!
//! Kubo and Cluster are operator infrastructure outside the egress guard (C9a): their own
//! `reqwest` client with `no_proxy()`, no redirects, `ipfs.timeout_seconds` per call and URLs
//! from configuration only. Pins and adds take a `CiphertextStream`, never plaintext; site
//! directories arrive as `DirectoryEntry` values built by `usecases/sites/build.rs` only.

pub mod cluster;
pub mod kubo;
pub mod remote;
