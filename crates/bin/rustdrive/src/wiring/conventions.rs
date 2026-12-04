//! Page-token signing (`api.signing_key`), shared by every api node.

use rustdrive_http::PageTokens;
use secrecy::ExposeSecret;

use crate::config::Config;

/// Tokens signed with `api.signing_key`. Without one, a random per-process key: tokens then
/// fail on other nodes and after a restart, which is acceptable only on a single dev node.
pub fn page_tokens(config: &Config) -> PageTokens {
    if let Some(key) = &config.api.signing_key {
        PageTokens::new(key.expose_secret().as_bytes())
    } else {
        warn_ephemeral();
        PageTokens::ephemeral()
    }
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

    fn round_trips(a: &PageTokens, b: &PageTokens) -> bool {
        let tenant: TenantId = "00000000-0000-0000-0000-000000000000".parse().unwrap();
        let binding = QueryBinding::new("x");
        let now = Timestamp::UNIX_EPOCH;
        let token = a.sign(tenant, &binding, &PageCursor("c".into()), now);
        b.verify(tenant, &binding, &token, now).is_ok()
    }

    #[test]
    fn nodes_sharing_the_configured_key_accept_each_others_tokens() {
        let mut config = Config::default();
        config.api.signing_key = Some("shared".into());
        assert!(round_trips(&page_tokens(&config), &page_tokens(&config)));
    }

    #[test]
    fn without_a_key_each_process_signs_with_its_own() {
        let config = Config::default();
        assert!(!round_trips(&page_tokens(&config), &page_tokens(&config)));
    }
}
