//! The S3-compatible endpoint (`--role s3`, design D-4a.2, decision C17 of D-4a.6).
//!
//! s3s parses requests, verifies `SigV4` through [`auth`] and serializes responses; every
//! supported operation of [`S3Gateway`]'s `impl S3` is a thin translation to the application's
//! use cases, through `usecases::object_paths` for buckets, keys and the credential's scope.
//! Operations outside the supported set keep s3s's `NotImplemented` (see [`unsupported`]).
//!
//! Module ownership (streams.md section 1.1):
//! - [`service`] (W1-CORE): the gateway, its `impl S3`, the router and the error mapping.
//! - [`auth`], [`buckets`], [`list`], [`read`] (W2-S3-READ).
//! - [`write`], [`multipart`], [`tagging`], [`unsupported`] (W2-S3-WRITE).
//!
//! Until their streams land, the operation bodies answer `501 NotImplemented`.

pub mod auth;
pub mod buckets;
pub mod list;
pub mod multipart;
pub mod read;
pub mod service;
pub mod tagging;
pub mod unsupported;
pub mod write;

pub use service::{S3Gateway, S3Settings, router, s3_error};
