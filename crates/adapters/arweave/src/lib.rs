//! Arweave adapter (phase 6, decisions C9, C10, C11, C14 and C19). W2-ARWEAVE-NODE implements
//! it; wave 1 is the skeleton with every module present.
//!
//! - [`ans104`]: data items and bundles (ANS-104: signature type 1, owner, target, anchor,
//!   Avro tags), checked against the specification's reference vectors (task 1.2).
//! - [`deep_hash`]: the deep hash (SHA-384) a data item's signature covers.
//! - [`wallet`]: the installation wallet (`arweave.wallet_file`, an Arweave JWK), RSA-PSS
//!   signing and the address; read only by the `worker` role, never logged.
//! - [`transport`]: `direct` (one ANS-104 bundle as a layer-1 transaction, `POST /tx` and
//!   256 KiB `POST /chunk` calls; arlocal) and `bundler` (Turbo-compatible `POST /tx`).
//! - [`gateway`]: `price`, `status`, `fetch_item` and the GraphQL `query`.
//! - [`manifest`]: the `arweave/paths` 0.2.0 path manifest of an Arweave site.
//!
//! Every request goes through the `EgressClient` with an allowlist of exactly the hosts of
//! `arweave.gateway_url` and `arweave.bundler_url` (C9c); large bodies use `send_stream`.
//! Items carry stored ciphertext, small JSON proofs, or published site files only.

pub mod ans104;
pub mod deep_hash;
pub mod gateway;
pub mod manifest;
pub mod transport;
pub mod wallet;
