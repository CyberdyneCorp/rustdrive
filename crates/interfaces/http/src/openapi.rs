//! The OpenAPI 3.1 document, generated from the route annotations and the `api-types` DTOs.
//!
//! `openapi/rustdrive.json` is this document, committed. It is never edited by hand: regenerate
//! it with `RUSTDRIVE_UPDATE_OPENAPI=1 cargo test -p rustdrive-http --test openapi` (or
//! `rustdrive openapi > openapi/rustdrive.json`). The test fails when the file is stale.

use utoipa::Modify;
use utoipa::OpenApi;
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};

use rustdrive_api_types::files::{OrderBy, UploadType};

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
    components(schemas(OrderBy, UploadType)),
    modifiers(&BearerAuth),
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

/// The complete document. The version field is fixed so the committed file does not change on
/// every release.
pub fn openapi() -> utoipa::openapi::OpenApi {
    let (_, mut doc) = routes::api().split_for_parts();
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
