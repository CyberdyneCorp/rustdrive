//! Page-token signing (`api.signing_key`), shared by every api node.

use anyhow::bail;
use rustdrive_http::PageTokens;
use secrecy::ExposeSecret;

use crate::config::Config;

/// Tokens signed with `api.signing_key`, which must be at least [`PageTokens::MIN_KEY_LEN`]
/// bytes: an empty or short key would let anyone forge page tokens. Without one, a random
/// per-process key: tokens then fail on other nodes and after a restart, which is acceptable
/// only on a single dev node.
pub fn page_tokens(config: &Config) -> anyhow::Result<PageTokens> {
    let Some(key) = &config.api.signing_key else {
        warn_ephemeral();
        return Ok(PageTokens::ephemeral());
    };
    let key = key.expose_secret().as_bytes();
    if key.len() < PageTokens::MIN_KEY_LEN {
        bail!(
            "api.signing_key must be at least {} bytes, got {}",
            PageTokens::MIN_KEY_LEN,
            key.len()
        );
    }
    Ok(PageTokens::new(key))
}

fn warn_ephemeral() {
    tracing::warn!(
        "api.signing_key is not set: page tokens use a random key and break across nodes \
         and restarts"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_application::ports::page::PageCursor;
    use rustdrive_domain::{TenantId, Timestamp};
    use rustdrive_http::conventions::QueryBinding;

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn round_trips(a: &PageTokens, b: &PageTokens) -> bool {
        let tenant: TenantId = "00000000-0000-0000-0000-000000000000".parse().unwrap();
        let binding = QueryBinding::new("x");
        let now = Timestamp::UNIX_EPOCH;
        let token = a
            .sign(tenant, &binding, &PageCursor("c".into()), now)
            .unwrap();
        b.verify(tenant, &binding, &token, now).is_ok()
    }

    fn with_key(key: &str) -> Config {
        let mut config = Config::default();
        config.api.signing_key = Some(key.into());
        config
    }

    #[test]
    fn nodes_sharing_the_configured_key_accept_each_others_tokens() {
        let config = with_key(KEY);
        let (a, b) = (page_tokens(&config).unwrap(), page_tokens(&config).unwrap());
        assert!(round_trips(&a, &b));
    }

    #[test]
    fn without_a_key_each_process_signs_with_its_own() {
        let config = Config::default();
        let (a, b) = (page_tokens(&config).unwrap(), page_tokens(&config).unwrap());
        assert!(!round_trips(&a, &b));
    }

    #[test]
    fn empty_and_short_keys_are_refused() {
        for key in ["", "shared", &KEY[1..]] {
            let err = page_tokens(&with_key(key)).unwrap_err();
            assert!(err.to_string().contains("at least 32 bytes"), "{err}");
        }
    }
}
