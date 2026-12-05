//! The `mcp` section: the MCP role's listener, its token audience and resource URL (decision
//! D-4b.5 C3), and the bounds of `read_file` (C7).

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use rustdrive_mcp::MCP_PATH;

use super::ConfigError;

/// Largest `mcp.read_chunk_bytes` accepted: what one tool result may carry to the model.
pub const MAX_READ_CHUNK_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    pub listen: SocketAddr,
    /// Required `aud` of `/mcp` access tokens: the `/mcp` resource's audience in Pyloros.
    /// Tokens for the REST API's audience are refused.
    pub audience: String,
    /// The public URL of `/mcp`, such as `https://drive.example.com/mcp`: the `resource` of
    /// the role's protected-resource document. Required by the `mcp` role. Its path must be
    /// `/mcp`, the path the role serves, so the URL a 401 names is the role's own document.
    pub resource_url: Option<String>,
    /// Most bytes `read_file` returns per call, cut back to a UTF-8 boundary.
    pub read_chunk_bytes: u64,
    /// Largest file `read_file` reads without an explicit range.
    pub read_max_file_bytes: u64,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8083)),
            audience: "rustdrive-mcp".into(),
            resource_url: None,
            read_chunk_bytes: 256 * 1024,
            read_max_file_bytes: 10 * 1024 * 1024,
        }
    }
}

impl McpConfig {
    /// Refuses limits and URLs that would silently change what the tools promise.
    pub fn ensure_valid(&self) -> Result<(), ConfigError> {
        if !(1..=MAX_READ_CHUNK_BYTES).contains(&self.read_chunk_bytes) {
            return Err(ConfigError::Invalid(format!(
                "mcp.read_chunk_bytes must be between 1 and {MAX_READ_CHUNK_BYTES}"
            )));
        }
        if self.read_max_file_bytes < self.read_chunk_bytes {
            return Err(ConfigError::Invalid(
                "mcp.read_max_file_bytes must be at least mcp.read_chunk_bytes".into(),
            ));
        }
        match self.resource_url.as_deref() {
            Some(url) if url_path(url) != Some(MCP_PATH) => Err(ConfigError::Invalid(format!(
                "mcp.resource_url must be an http:// or https:// URL whose path is {MCP_PATH}"
            ))),
            _ => Ok(()),
        }
    }

    /// Refuses an empty `mcp.audience` or one equal to `identity.audience`: either would let
    /// `/mcp` accept tokens issued for the REST API (C3).
    pub fn ensure_own_audience(&self, api_audience: &str) -> Result<(), ConfigError> {
        let audience = self.audience.trim();
        if audience.is_empty() || audience == api_audience.trim() {
            return Err(ConfigError::Invalid(
                "mcp.audience must be set and differ from identity.audience".into(),
            ));
        }
        Ok(())
    }
}

/// The path of an http(s) URL with a host and no query or fragment (`""` when it has no
/// path); `None` for anything else.
fn url_path(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    if rest.contains(['?', '#']) {
        return None;
    }
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    (!host.is_empty()).then_some(path)
}

/// Whether `url` is an http(s) URL with a host and no query or fragment.
pub fn is_http_url(url: &str) -> bool {
    url_path(url).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_match_decision_c7() {
        let c = McpConfig::default();
        assert!(c.ensure_valid().is_ok());
        assert_eq!(c.read_chunk_bytes, 262_144);
        assert_eq!(c.read_max_file_bytes, 10 << 20);
        assert_eq!(c.audience, "rustdrive-mcp");
    }

    #[test]
    fn out_of_range_limits_are_refused_by_name() {
        for (chunk, max) in [(0, 10), (MAX_READ_CHUNK_BYTES + 1, u64::MAX), (100, 99)] {
            let c = McpConfig {
                read_chunk_bytes: chunk,
                read_max_file_bytes: max,
                ..McpConfig::default()
            };
            let err = c.ensure_valid().unwrap_err().to_string();
            assert!(err.contains("mcp.read_"), "{err}");
        }
    }

    #[test]
    fn the_resource_url_must_be_http() {
        for (url, ok) in [
            ("https://drive.example/mcp", true),
            ("http://127.0.0.1:8083/mcp", true),
            ("drive.example/mcp", false),
            ("https:///mcp", false),
            // The role serves only `/mcp` and its document; any other path would make a 401
            // name a document this role does not serve (or the api role's, on a shared host).
            ("https://drive.example", false),
            ("https://drive.example/", false),
            ("https://drive.example/mcp/", false),
            ("https://drive.example/agents/mcp", false),
            ("https://drive.example/mcp?x=1", false),
        ] {
            let c = McpConfig {
                resource_url: Some(url.into()),
                ..McpConfig::default()
            };
            assert_eq!(c.ensure_valid().is_ok(), ok, "{url}");
        }
    }

    #[test]
    fn the_audience_must_be_set_and_not_the_api_audience() {
        for (audience, ok) in [
            ("rustdrive-mcp", true),
            ("", false),
            ("  ", false),
            ("rustdrive", false),
        ] {
            let c = McpConfig {
                audience: audience.into(),
                ..McpConfig::default()
            };
            let result = c.ensure_own_audience("rustdrive");
            assert_eq!(result.is_ok(), ok, "{audience:?}");
            if let Err(err) = result {
                let err = err.to_string();
                assert!(err.contains("mcp.audience") && err.contains("identity.audience"));
            }
        }
    }

    #[test]
    fn http_urls_need_a_host() {
        assert!(is_http_url("https://drive.example"));
        assert!(is_http_url("http://127.0.0.1:8080/base"));
        assert!(!is_http_url("drive.example.com"));
        assert!(!is_http_url("https://"));
        assert!(!is_http_url("ftp://drive.example"));
    }
}
