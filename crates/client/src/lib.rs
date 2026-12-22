//! Rust client of the Rustdrive REST API (decision A9): hand-written on the wire types of
//! `rustdrive-api-types`, the same types the server's OpenAPI document is generated from, so a
//! DTO change breaks the client at compile time.
//!
//! Every `/v1` operation of `openapi/rustdrive.json` has one method on [`Client`] (named after
//! its `operationId`; `createFile` has two, [`Client::create_file`] and
//! [`Client::upload_file`]). Error answers become [`Error::Api`] with the server's stable
//! [`ErrorCode`](types::ErrorCode); [`collect_all`] follows `nextPageToken` across pages.
//!
//! The public share-link and file-request operations (`/v1/s/{token}`, `/v1/r/{token}`) take
//! the token as an argument. They never send the tenant header; share-link calls never send the
//! bearer token, and file-request calls send it only when the client has one (an optional
//! sign-in). Transport errors of these calls drop the request URL, which holds the token.

mod admin;
mod annotations;
pub mod auth;
mod changes;
mod client;
mod comments;
mod consistency;
mod content;
mod drives;
mod error;
mod file_requests;
mod files;
pub mod follow;
mod groups;
mod labels;
mod links;
mod local_files;
mod me;
mod metadata;
mod operator;
mod pagination;
pub mod plain_text;
pub mod resume;
mod search;
mod sharing;
mod thumbnails;
mod uploads;
mod versions;
// Phase 4a.
mod access_keys;
// Phase 5.
mod hooks;
mod webhooks;
// Phase 6.
mod publishing;
// Quotas.
mod usage;
// Retention and legal hold.
mod retention;
// AI insights.
mod insights;

pub use client::Client;
pub use content::{ByteRange, ByteStream, DownloadOptions, UploadTarget};
pub use error::{ApiError, Error, Result};
pub use files::{PartialFile, PartialFileList};
pub use insights::InsightsAnswer;
pub use pagination::{Page, collect_all};
pub use publishing::{ArchiveOutcome, PublishOutcome};
pub use rustdrive_api_types as types;
pub use thumbnails::Thumbnail;
pub use uploads::{ChunkAck, NewUpload, TusCapabilities, UploadOffset};
