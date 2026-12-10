//! The phase-6 exit gate (openspec/changes/archive/2026-12-09-phase-6-decentralized-publishing, tasks 2.6, 3.4,
//! 4.3, 5.4, 5.5, 5.9, 7.1, 7.2 and 7.5): the publishing use cases against the real Kubo,
//! IPFS Cluster and arlocal, and `serve --role api,worker` plus `serve --role sites` end to end.
//!
//! The in-process tests run the use cases and their jobs over the fake database and blob store
//! with the real adapters; they are named `ipfs_kubo_*` and `arlocal_*` so `decentral.yml` runs
//! them. `served_*` runs real nodes against Postgres, RustFS, Kubo and arlocal
//! (`publishing.yml`). Each test is skipped while the variables naming its services are unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

#[path = "../support/mod.rs"]
mod support;

mod anchors;
mod archive;
mod boundary;
mod ipfs;
mod nodes;
mod served;
mod sites;
