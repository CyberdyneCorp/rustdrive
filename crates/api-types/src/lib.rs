//! Wire types of the Rustdrive REST API (decision A9).
//!
//! A pure crate: serde and utoipa only, no I/O and no other workspace crate. The server
//! (`rustdrive-http`) and the client (`rustdrive-client`) both use these types, and
//! `openapi/rustdrive.json` is generated from them. JSON field names are camelCase.

pub mod admin;
pub mod changes;
pub mod drives;
pub mod files;
pub mod headers;
pub mod problem;
pub mod versions;

pub use problem::{ErrorCode, Problem};

use serde::{Deserialize, Serialize};
use utoipa::IntoParams;

/// Largest `pageSize` any list endpoint accepts.
pub const MAX_PAGE_SIZE: u16 = 1000;
/// `pageSize` when the client sends none.
pub const DEFAULT_PAGE_SIZE: u16 = 100;
/// Largest body the simple upload accepts; larger files use `POST /v1/uploads` (tus).
pub const SIMPLE_UPLOAD_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Paging parameters of list endpoints without other filters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct PageQuery {
    /// 1 to 1000, default 100.
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}
