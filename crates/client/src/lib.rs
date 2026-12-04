//! Rust client of the Rustdrive REST API (decision A9): hand-written on the wire types of
//! `rustdrive-api-types`, the same types the server's OpenAPI document is generated from, so a
//! DTO change breaks the client at compile time.
//!
//! Every `/v1` operation of `openapi/rustdrive.json` has one method on [`Client`] (named after
//! its `operationId`; `createFile` has two, [`Client::create_file`] and
//! [`Client::upload_file`]). Error answers become [`Error::Api`] with the server's stable
//! [`ErrorCode`](types::ErrorCode); [`collect_all`] follows `nextPageToken` across pages.

mod admin;
mod changes;
mod client;
mod content;
mod drives;
mod error;
mod files;
mod pagination;
mod uploads;
mod versions;

pub use client::Client;
pub use content::{ByteRange, ByteStream, DownloadOptions, UploadTarget};
pub use error::{ApiError, Error, Result};
pub use files::{PartialFile, PartialFileList};
pub use pagination::{Page, collect_all};
pub use rustdrive_api_types as types;
pub use uploads::{ChunkAck, NewUpload, TusCapabilities, UploadOffset};
