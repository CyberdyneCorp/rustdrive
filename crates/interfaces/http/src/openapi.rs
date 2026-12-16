//! The OpenAPI 3.1 document, generated from the route annotations and the `api-types` DTOs.
//!
//! `openapi/rustdrive.json` is this document, committed. It is never edited by hand: regenerate
//! it with `RUSTDRIVE_UPDATE_OPENAPI=1 cargo test -p rustdrive-http --test openapi` (or
//! `rustdrive openapi > openapi/rustdrive.json`). The test fails when the file is stale.

use serde_json::{Value, json};
use utoipa::Modify;
use utoipa::OpenApi;
use utoipa::openapi::extensions::ExtensionsBuilder;
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};

use rustdrive_api_types::annotations::Anchor;
use rustdrive_api_types::files::{OrderBy, UploadType};
use rustdrive_api_types::usage::UserUsageSort;
use rustdrive_domain::search::fields::KEYWORDS;
use rustdrive_domain::search::{FIELDS, FieldSpec, MAX_IN_VALUES, MAX_QUERY_CHARS, MAX_TERMS};

use crate::routes;

/// Top-level document metadata; paths and schemas come from the routes.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Rustdrive API",
        description = "Multi-tenant, end-to-end encrypted drive. Errors are RFC 9457 \
                       problem+json with a stable `code`.",
        license(name = "Proprietary", identifier = "LicenseRef-Proprietary"),
    ),
    // Enums used only in query parameters are not collected from the routes.
    // `Anchor` is named by requests that take the anchor as raw JSON (validated to 422).
    components(schemas(OrderBy, UploadType, Anchor, UserUsageSort)),
    modifiers(&BearerAuth, &FilterFields),
    tags(
        (name = "files", description = "Files, folders and shortcuts"),
        (name = "trash", description = "Trash and restore"),
        (name = "uploads", description = "Resumable uploads (tus 1.0)"),
        (name = "versions", description = "File versions"),
        (name = "drives", description = "Drives and shared-drive membership"),
        (name = "changes", description = "Change feed"),
        (name = "sharing", description = "Grants, ownership transfer and shared-with-me"),
        (name = "links", description = "Share links and their public resolution"),
        (name = "requests", description = "File requests and their public uploads"),
        (name = "admin", description = "Audit log, keys, jobs and groups"),
        (name = "metadata", description = "Namespaced metadata documents and their JSON Schemas"),
        (name = "labels", description = "The tenant's label catalog and labels on files"),
        (name = "annotations", description = "Anchored annotations on files"),
        (name = "comments", description = "Threaded comments with mentions"),
        (name = "access-keys", description = "S3 access keys and WebDAV app passwords"),
        (name = "account", description = "The caller"),
        (name = "usage", description = "Storage usage, limits and per-user caps"),
        (name = "retention", description = "Retention policies and legal holds"),
        (name = "webhooks", description = "Signed webhook subscriptions and their delivery log"),
        (name = "hooks", description = "WebAssembly upload hook components and bindings"),
        (name = "storage", description = "IPFS pins, Arweave archives and per-file storage state"),
        (name = "sites", description = "Folders published as static websites"),
        (name = "operator", description = "Read-only installation view for operators \
                                           (`drive.operator.read` in the operator organization; \
                                           served only with `operator.enabled`)"),
    ),
)]
pub(crate) struct ApiDoc;

/// The `bearer` security scheme every authenticated operation names: a Pyloros access token
/// whose scopes (`rustdrive:read`, `rustdrive:write`, `rustdrive:admin`) each operation lists.
/// The public `/v1/s/{token}` and `/v1/r/{token}` operations name none: their path token is
/// the credential.
struct BearerAuth;

impl Modify for BearerAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "bearer",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("JWT")
                    .build(),
            ),
        );
    }
}

/// `x-filter-fields` at the document root: the search filter language's fields (the `q`
/// parameter of `GET /v1/files`), generated from the parser's catalog so clients suggest
/// exactly what the server accepts (task 6.7, design D-3.6).
struct FilterFields;

impl Modify for FilterFields {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let extensions = ExtensionsBuilder::new()
            .add("x-filter-fields", filter_fields())
            .build();
        openapi
            .extensions
            .get_or_insert_with(Default::default)
            .merge(extensions);
    }
}

/// The catalog and the query limits as JSON.
pub(crate) fn filter_fields() -> Value {
    json!({
        "maxQueryChars": MAX_QUERY_CHARS,
        "maxTerms": MAX_TERMS,
        "maxInValues": MAX_IN_VALUES,
        "keywords": KEYWORDS,
        "fields": FIELDS.iter().map(field_json).collect::<Vec<_>>(),
    })
}

fn field_json(spec: &FieldSpec) -> Value {
    let operators: Vec<&str> = spec.operators.iter().map(|op| op.token()).collect();
    json!({
        "name": spec.name.as_str(),
        "syntax": spec.syntax,
        "value": spec.value.as_str(),
        "operators": operators,
        "description": spec.description,
        "example": spec.example,
    })
}

/// The complete document. The version field is fixed so the committed file does not change on
/// every release.
pub fn openapi() -> utoipa::openapi::OpenApi {
    let (_, mut doc) = routes::api().merge(routes::operator()).split_for_parts();
    doc.info.version = "1".into();
    doc
}

/// The document as committed in `openapi/rustdrive.json`: pretty JSON with a final newline.
pub fn openapi_json() -> String {
    let mut json = openapi()
        .to_pretty_json()
        .unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"));
    json.push('\n');
    json
}
