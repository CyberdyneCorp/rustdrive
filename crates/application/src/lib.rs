//! Use cases and the ports they depend on.
//!
//! Adapters and interfaces depend on this crate; this crate depends only on `rustdrive-domain`.
//! Every external system (object store, database, identity provider, KMS) is reached through a
//! port defined here, so it can be swapped or mocked (decision D1).

pub mod blob;
pub mod health;

pub use blob::{
    BlobError, BlobStore, ByteRange, ByteStream, CompletedPart, ListPage, ObjectInfo, UploadId,
};
pub use health::{HealthProbe, ProbeError};
