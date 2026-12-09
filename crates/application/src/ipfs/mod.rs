//! IPFS helpers without I/O (phase 6).
//!
//! - [`unixfs`]: the streaming UnixFS builder that computes a file's CID locally, so the
//!   `ipfs.pin` job can check the CID the node returns before pinning (decision C6).

pub mod unixfs;
