//! OAuth 2.0 protected-resource metadata (RFC 9728), served at
//! `/.well-known/oauth-protected-resource` by the api role (phase 4b C10) and at
//! `/.well-known/oauth-protected-resource/mcp` by the mcp role (C3). Field names follow the
//! RFC (`snake_case`); the document is not part of the `/v1` contract.

use serde::{Deserialize, Serialize};

/// Where an RFC 9728 document lives: this prefix, then the resource URL's path.
pub const PROTECTED_RESOURCE_PATH: &str = "/.well-known/oauth-protected-resource";

/// What a client learns about a protected resource before it signs in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedResourceMetadata {
    /// The resource's URL; a client refuses metadata naming another resource.
    pub resource: String,
    /// The issuers whose tokens the resource accepts.
    pub authorization_servers: Vec<String>,
    /// The scopes the resource understands.
    pub scopes_supported: Vec<String>,
    /// How the token is sent: `header` only.
    pub bearer_methods_supported: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_name: Option<String>,
    /// The public OAuth client the Rustdrive CLI and TUI sign in as (api role only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustdrive_cli_client_id: Option<String>,
}

impl ProtectedResourceMetadata {
    /// Metadata for `resource`, accepting tokens of `issuer` sent in the `Authorization`
    /// header.
    pub fn new(resource: &str, issuer: &str, scopes: &[&str]) -> Self {
        Self {
            resource: resource.to_owned(),
            authorization_servers: vec![issuer.to_owned()],
            scopes_supported: scopes.iter().map(|s| (*s).to_owned()).collect(),
            bearer_methods_supported: vec!["header".to_owned()],
            resource_name: None,
            rustdrive_cli_client_id: None,
        }
    }
}

/// The URL of `resource`'s metadata document: the well-known prefix inserted between the
/// origin and the path (RFC 9728 section 3.1), so `https://d.example/mcp` has its document at
/// `https://d.example/.well-known/oauth-protected-resource/mcp`. A trailing `/` is ignored.
pub fn metadata_url(resource: &str) -> String {
    let resource = resource.trim_end_matches('/');
    let after_scheme = resource.find("://").map_or(0, |i| i + 3);
    let path_start = resource[after_scheme..]
        .find('/')
        .map_or(resource.len(), |i| after_scheme + i);
    let (origin, path) = resource.split_at(path_start);
    format!("{origin}{PROTECTED_RESOURCE_PATH}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_document_sits_between_origin_and_path() {
        assert_eq!(
            metadata_url("https://d.example/mcp"),
            "https://d.example/.well-known/oauth-protected-resource/mcp"
        );
        assert_eq!(
            metadata_url("http://127.0.0.1:8083/mcp/"),
            "http://127.0.0.1:8083/.well-known/oauth-protected-resource/mcp"
        );
        assert_eq!(
            metadata_url("https://d.example/"),
            "https://d.example/.well-known/oauth-protected-resource"
        );
    }

    #[test]
    fn rfc_field_names_and_optional_fields_left_out() {
        let doc = ProtectedResourceMetadata::new("https://d", "https://id", &["rustdrive:read"]);
        let json = serde_json::to_value(&doc).unwrap_or_default();
        assert_eq!(json["authorization_servers"][0], "https://id");
        assert_eq!(json["bearer_methods_supported"][0], "header");
        assert!(json.get("rustdrive_cli_client_id").is_none());
    }
}
