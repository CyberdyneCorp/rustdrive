//! Wire types of the Rustdrive REST API (decision A9).
//!
//! A pure crate: serde and utoipa only, no I/O and no other workspace crate. The server
//! (`rustdrive-http`) and the client (`rustdrive-client`) both use these types, and
//! `openapi/rustdrive.json` is generated from them. JSON field names are camelCase.

pub mod admin;
pub mod annotations;
pub mod changes;
pub mod comments;
pub mod drives;
pub mod file_requests;
pub mod files;
pub mod headers;
pub mod labels;
pub mod links;
pub mod me;
pub mod metadata;
pub mod oauth;
pub mod operator;
pub mod problem;
pub mod sharing;
pub mod versions;
// Phase 4a.
pub mod access_keys;
pub mod bucket_aliases;
// Phase 5.
pub mod egress;
pub mod hooks;
pub mod webhooks;
// Phase 6.
pub mod anchoring;
pub mod credits;
pub mod sites;
pub mod storage;
// Quotas and usage metering.
pub mod usage;
// Retention and legal hold.
pub mod legal_holds;
pub mod retention;
// AI insights.
pub mod insights;

pub use problem::{ErrorCode, Problem, SchemaViolation};

use serde::{Deserialize, Serialize};
use utoipa::IntoParams;

/// Largest `pageSize` any list endpoint accepts.
pub const MAX_PAGE_SIZE: u16 = 1000;
/// `pageSize` when the client sends none.
pub const DEFAULT_PAGE_SIZE: u16 = 100;
/// Largest body the simple upload accepts; larger files use `POST /v1/uploads` (tus).
pub const SIMPLE_UPLOAD_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Raw bytes in a request or response body (file content, tus chunks). Documentation only:
/// handlers stream bodies, they never deserialize this type.
#[derive(Debug, Clone, Copy)]
pub struct Binary;

impl utoipa::PartialSchema for Binary {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{KnownFormat, ObjectBuilder, SchemaFormat, Type};
        ObjectBuilder::new()
            .schema_type(Type::String)
            .format(Some(SchemaFormat::KnownFormat(KnownFormat::Binary)))
            .into()
    }
}

impl utoipa::ToSchema for Binary {}

/// Paging parameters of list endpoints without other filters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct PageQuery {
    /// 1 to 1000, default 100.
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}
