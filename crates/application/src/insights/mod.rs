//! AI insights (change `ai-metadata-pipeline`): the settings, the metrics and the contract suite
//! of the repositories.
//!
//! [`AiSettings`] is what the use cases need of `ai.*`; the gateway's address, key and models
//! stay with its adapter. `contract` (feature `fakes`) is the suite every adapter of
//! [`InsightRepo`](crate::ports::InsightRepo), [`AiConsentRepo`](crate::ports::AiConsentRepo) and
//! [`AiUsageRepo`](crate::ports::AiUsageRepo) passes. The rules are in
//! [`rustdrive_domain::insight`] and [`rustdrive_domain::ai_consent`]; consent, the requests, the
//! `ai.process` job and `ai.sweep` are in [`crate::usecases::ai`].

#[cfg(any(test, feature = "fakes"))]
pub mod contract;
pub mod metrics;

use rustdrive_domain::AiProvider;

/// `ai.*` (AI2, AI3, AI15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiSettings {
    /// Off: no file offers insights, none are made or shown; stored ones stay until purged.
    pub enabled: bool,
    /// Who receives the files: what an organization consents to. `None` until configured.
    pub provider: Option<AiProvider>,
    /// The operator's notice, shown before an admin consents.
    pub notice: String,
    /// The connection to the gateway is encrypted (HTTPS); the consent screen says so if not.
    pub encrypted_transport: bool,
    /// The most bytes of a text that are sent; the rest is cut.
    pub max_text_bytes: u64,
    /// Files an organization may ask for per UTC day.
    pub daily_files_per_tenant: u32,
    /// This build can turn a picture into what the gateway is sent (it embeds the decoder of
    /// thumbnails). The binary sets it at startup; without it only text is described.
    pub pictures: bool,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: None,
            notice: String::new(),
            encrypted_transport: true,
            max_text_bytes: 200_000,
            daily_files_per_tenant: 500,
            pictures: false,
        }
    }
}

impl AiSettings {
    /// The provider files may be sent to, given an organization's consent: `None` while the
    /// operator has the feature off.
    pub fn active_provider(&self) -> Option<&AiProvider> {
        self.provider.as_ref().filter(|_| self.enabled)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{AiProviderId, NoticeHash};

    use super::*;

    #[test]
    fn there_is_a_provider_only_while_the_operator_has_it_on() {
        let provider = AiProvider {
            id: AiProviderId::parse("gateway").unwrap(),
            notice: NoticeHash::of("Kept nowhere."),
        };
        let off = AiSettings::default();
        assert!(!off.enabled, "off by default (AI2)");
        assert_eq!(off.active_provider(), None);
        let configured = AiSettings {
            provider: Some(provider.clone()),
            ..off
        };
        assert_eq!(configured.active_provider(), None, "configured, still off");
        let on = AiSettings {
            enabled: true,
            ..configured
        };
        assert_eq!(on.active_provider(), Some(&provider));
    }
}
