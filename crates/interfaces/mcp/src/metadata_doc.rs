//! The `mcp` role's protected-resource document (RFC 9728, decision C3): it names the issuer
//! (Pyloros) an MCP client registers with and gets tokens from, and the scopes the tools use.
//! A 401 from `/mcp` points at it through `WWW-Authenticate: Bearer resource_metadata="…"`.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use rustdrive_api_types::oauth::ProtectedResourceMetadata;
use rustdrive_domain::Scope;

use crate::McpSettings;

/// Where the document is served: the well-known prefix followed by [`crate::MCP_PATH`].
pub const PATH: &str = "/.well-known/oauth-protected-resource/mcp";

/// The scopes the tools need (C4); `rustdrive:admin` is not one of them.
pub const SCOPES: [Scope; 3] = [Scope::Read, Scope::Write, Scope::Share];

/// The document for `settings`.
pub fn document(settings: &McpSettings) -> ProtectedResourceMetadata {
    let scopes = SCOPES.map(Scope::as_str);
    let mut document =
        ProtectedResourceMetadata::new(&settings.resource_url, &settings.issuer, &scopes);
    document.resource_name = Some("Rustdrive MCP".to_owned());
    document
}

/// The URL a 401 names: the document of `mcp.resource_url`.
pub fn metadata_url(settings: &McpSettings) -> String {
    rustdrive_api_types::oauth::metadata_url(&settings.resource_url)
}

pub(crate) async fn serve(
    State(settings): State<Arc<McpSettings>>,
) -> Json<ProtectedResourceMetadata> {
    Json(document(&settings))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> McpSettings {
        McpSettings {
            resource_url: "https://drive.example/mcp".into(),
            issuer: "https://id.example".into(),
            read_chunk_bytes: 1,
            read_max_file_bytes: 1,
        }
    }

    #[test]
    fn names_the_issuer_the_resource_and_the_tool_scopes() {
        let doc = document(&settings());
        assert_eq!(doc.resource, "https://drive.example/mcp");
        assert_eq!(doc.authorization_servers, ["https://id.example"]);
        assert_eq!(
            doc.scopes_supported,
            ["rustdrive:read", "rustdrive:write", "rustdrive:share"]
        );
        assert_eq!(doc.rustdrive_cli_client_id, None);
    }

    #[test]
    fn the_metadata_url_is_served_by_this_router() {
        let url = metadata_url(&settings());
        assert_eq!(url, format!("https://drive.example{PATH}"));
    }
}
