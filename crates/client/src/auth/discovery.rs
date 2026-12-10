//! Finding the authorization server: the Rustdrive server's protected-resource document
//! (RFC 9728) names the issuer and the CLI's client ID, and the issuer's OpenID configuration
//! names its endpoints.

use std::net::IpAddr;

use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::error::AuthError;
use super::store::server_key;

/// Path of the protected-resource document under the server's base URL (decision C10).
const PROTECTED_RESOURCE_PATH: &str = ".well-known/oauth-protected-resource";
/// Path of the OpenID configuration under the issuer (OpenID Connect Discovery 1.0).
const OPENID_CONFIGURATION_PATH: &str = ".well-known/openid-configuration";

/// What `login` learns from the Rustdrive server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAuth {
    /// The authorization server (the first of `authorization_servers`).
    pub issuer: String,
    /// The public OAuth client the CLI and TUI sign in as (`rustdrive_cli_client_id`).
    pub client_id: Option<String>,
}

#[derive(Deserialize)]
struct ProtectedResource {
    /// Must be the server asked (RFC 9728 section 3.3).
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    rustdrive_cli_client_id: Option<String>,
}

/// The issuer's endpoints the device flow, refresh and sign-out use.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProviderMetadata {
    pub issuer: String,
    pub token_endpoint: String,
    /// Absent when the issuer does not offer the device grant; login then fails.
    #[serde(default)]
    pub device_authorization_endpoint: Option<String>,
    /// Absent when the issuer offers no revocation; sign-out then only forgets the tokens.
    #[serde(default)]
    pub revocation_endpoint: Option<String>,
}

/// Reads `<server>/.well-known/oauth-protected-resource`. The server must be secure, and the
/// document's `resource` must be the server itself.
pub async fn discover_server(
    http: &reqwest::Client,
    server: &str,
) -> Result<ServerAuth, AuthError> {
    require_secure(server)?;
    let server = server_key(server);
    let url = well_known(&server, PROTECTED_RESOURCE_PATH)?;
    let document: ProtectedResource = get_json(http, url).await?;
    check_resource(document.resource.as_deref(), &server)?;
    let issuer = document
        .authorization_servers
        .into_iter()
        .next()
        .ok_or_else(|| AuthError::Discovery(format!("{server} names no authorization server")))?;
    require_secure(&issuer)?;
    Ok(ServerAuth {
        issuer,
        client_id: document.rustdrive_cli_client_id,
    })
}

/// RFC 9728 section 3.3: metadata for another resource is refused.
fn check_resource(resource: Option<&str>, server: &str) -> Result<(), AuthError> {
    match resource {
        Some(resource) if trim_slash(resource) == server => Ok(()),
        Some(resource) => Err(AuthError::Discovery(format!(
            "the protected-resource document of {server} describes another resource, {resource}"
        ))),
        None => Err(AuthError::Discovery(format!(
            "the protected-resource document of {server} names no resource"
        ))),
    }
}

impl ProviderMetadata {
    /// Reads `<issuer>/.well-known/openid-configuration`. Its `issuer` must be the one asked
    /// for, and every endpoint must be secure.
    pub async fn discover(http: &reqwest::Client, issuer: &str) -> Result<Self, AuthError> {
        require_secure(issuer)?;
        let url = well_known(issuer, OPENID_CONFIGURATION_PATH)?;
        let metadata: Self = get_json(http, url).await?;
        if trim_slash(&metadata.issuer) != trim_slash(issuer) {
            return Err(AuthError::Discovery(format!(
                "the configuration of {issuer} names another issuer, {}",
                metadata.issuer
            )));
        }
        metadata.check_endpoints()?;
        Ok(metadata)
    }

    fn check_endpoints(&self) -> Result<(), AuthError> {
        require_secure(&self.token_endpoint)?;
        for endpoint in [
            &self.device_authorization_endpoint,
            &self.revocation_endpoint,
        ]
        .into_iter()
        .flatten()
        {
            require_secure(endpoint)?;
        }
        Ok(())
    }
}

/// Comma-separated hosts (`host` or `host:port`) the client may also reach over plain HTTP,
/// besides loopback addresses: an explicit opt-in for test clients inside a cluster without TLS
/// (the kind chaos run's client pod reaching the api Service). Tokens travel to them in the
/// clear, so it is never set against a real deployment. Unset or empty: loopback only.
pub const INSECURE_HTTP_HOSTS_ENV: &str = "RUSTDRIVE_INSECURE_HTTP_HOSTS";

/// Tokens and codes travel to these URLs, so they must use HTTPS, or HTTP on a loopback
/// address (a local stack) or on a host listed in [`INSECURE_HTTP_HOSTS_ENV`].
pub(crate) fn require_secure(url: &str) -> Result<(), AuthError> {
    let listed = std::env::var(INSECURE_HTTP_HOSTS_ENV).unwrap_or_default();
    require_secure_with(url, &listed)
}

/// [`require_secure`] with the value of [`INSECURE_HTTP_HOSTS_ENV`] given.
fn require_secure_with(url: &str, insecure_hosts: &str) -> Result<(), AuthError> {
    let parsed = Url::parse(url).map_err(|e| AuthError::Discovery(format!("{url}: {e}")))?;
    let secure = match parsed.scheme() {
        "https" => true,
        "http" => is_loopback(&parsed) || is_listed(&parsed, insecure_hosts),
        _ => false,
    };
    if secure {
        Ok(())
    } else {
        Err(AuthError::Discovery(format!(
            "{url} is not HTTPS (plain HTTP is allowed on loopback addresses only)"
        )))
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

/// Whether the URL's host, or its host and port, is one of the comma-separated `hosts`. Host
/// names compare without regard to case; a listed `host:port` allows that port only.
fn is_listed(url: &Url, hosts: &str) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host_port = url
        .port_or_known_default()
        .map(|port| format!("{host}:{port}"));
    hosts
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            entry.eq_ignore_ascii_case(host)
                || host_port
                    .as_deref()
                    .is_some_and(|host_port| entry.eq_ignore_ascii_case(host_port))
        })
}

/// `<base>/<path>`, keeping any path prefix of `base`.
fn well_known(base: &str, path: &str) -> Result<Url, AuthError> {
    let joined = format!("{}/{path}", trim_slash(base));
    Url::parse(&joined).map_err(|e| AuthError::Discovery(format!("{base}: {e}")))
}

fn trim_slash(url: &str) -> &str {
    url.trim_end_matches('/')
}

async fn get_json<T: DeserializeOwned>(http: &reqwest::Client, url: Url) -> Result<T, AuthError> {
    let response = http.get(url.clone()).send().await?;
    let status = response.status();
    if status != StatusCode::OK {
        return Err(AuthError::Discovery(format!("{url} answered {status}")));
    }
    let body = response.bytes().await?;
    serde_json::from_slice(&body).map_err(|e| AuthError::Discovery(format!("{url}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_or_loopback_http_only() {
        for ok in [
            "https://id.example.com",
            "http://127.0.0.1:28000",
            "http://localhost:8080/realm",
            "http://[::1]:9000",
        ] {
            assert!(require_secure(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://id.example.com",
            "http://10.0.0.5",
            "ftp://127.0.0.1",
            "not a url",
        ] {
            assert!(
                matches!(require_secure(bad), Err(AuthError::Discovery(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn plain_http_only_on_the_listed_hosts() {
        let listed = " rustdrive-api:8080 , Drive.Internal ";
        for ok in [
            "http://rustdrive-api:8080",
            "http://rustdrive-api:8080/v1",
            "http://drive.internal",
            "http://DRIVE.internal:9000",
            "http://127.0.0.1:28000",
            "https://elsewhere.example",
        ] {
            assert!(require_secure_with(ok, listed).is_ok(), "{ok}");
        }
        for bad in [
            // Another port, another host, a host that merely ends like a listed one.
            "http://rustdrive-api:9000",
            "http://rustdrive-api",
            "http://other-api:8080",
            "http://evil-drive.internal",
            "ftp://rustdrive-api:8080",
        ] {
            assert!(
                matches!(
                    require_secure_with(bad, listed),
                    Err(AuthError::Discovery(_))
                ),
                "{bad}"
            );
        }
        for empty in ["", " , "] {
            assert!(require_secure_with("http://rustdrive-api:8080", empty).is_err());
        }
    }

    #[test]
    fn the_resource_must_be_the_server_asked() {
        let server = "https://drive.example.com";
        assert!(check_resource(Some("https://drive.example.com/"), server).is_ok());
        for bad in [Some("https://other.example.com"), None] {
            assert!(
                matches!(check_resource(bad, server), Err(AuthError::Discovery(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn well_known_paths_keep_the_base_path() {
        assert_eq!(
            well_known("https://drive.example.com/", PROTECTED_RESOURCE_PATH)
                .unwrap()
                .as_str(),
            "https://drive.example.com/.well-known/oauth-protected-resource"
        );
        assert_eq!(
            well_known("https://id.example.com/realms/a", OPENID_CONFIGURATION_PATH)
                .unwrap()
                .as_str(),
            "https://id.example.com/realms/a/.well-known/openid-configuration"
        );
    }

    #[test]
    fn insecure_endpoints_in_the_configuration_are_refused() {
        let metadata = ProviderMetadata {
            issuer: "https://id.example.com".into(),
            token_endpoint: "https://id.example.com/token".into(),
            device_authorization_endpoint: Some("http://id.example.com/device".into()),
            revocation_endpoint: None,
        };
        assert!(matches!(
            metadata.check_endpoints(),
            Err(AuthError::Discovery(_))
        ));
    }
}
