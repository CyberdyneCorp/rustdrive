//! An organization's consent to AI processing (change `ai-metadata-pipeline`, decisions AI2,
//! AI15 and AI17).
//!
//! The operator names who runs the model gateway ([`AiProvider`]): a short name and a notice
//! saying where files go. An admin of the organization reads the notice and consents; the
//! [`AiConsent`] holds for that provider and that notice only. Files may be sent only while it
//! is [`ConsentState::InForce`].

use std::fmt;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::Timestamp;
use crate::ids::{SubjectId, TenantId};

/// How long the insights of an organization whose consent lapsed are kept, hidden, before
/// `ai.sweep` deletes them (AI17).
pub const LAPSED_CONSENT_GRACE: Duration = Duration::from_hours(30 * 24);

/// The operator's short name for the gateway (`ai.provider_id`):
/// `^[a-z0-9][a-z0-9_.-]{0,63}$`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AiProviderId(String);

/// A provider name that breaks the syntax.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "a provider ID is 1 to 64 characters of a-z, 0-9, '_', '.' and '-', starting with a-z or 0-9"
)]
pub struct InvalidAiProviderId;

impl AiProviderId {
    pub const MAX_LEN: usize = 64;

    pub fn parse(id: &str) -> Result<Self, InvalidAiProviderId> {
        let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        let first_ok = id.bytes().next().is_some_and(alphanumeric);
        let rest_ok = id
            .bytes()
            .all(|b| alphanumeric(b) || matches!(b, b'_' | b'.' | b'-'));
        if first_ok && rest_ok && id.len() <= Self::MAX_LEN {
            Ok(Self(id.to_owned()))
        } else {
            Err(InvalidAiProviderId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AiProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The SHA-256 of the operator's notice (`ai.provider_notice`), byte for byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NoticeHash([u8; 32]);

impl NoticeHash {
    pub fn of(notice: &str) -> Self {
        Self(Sha256::digest(notice.as_bytes()).into())
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Reads what [`Display`](fmt::Display) writes, in either case; `None` for anything else.
    pub fn from_hex(hex: &str) -> Option<Self> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(hex, &mut bytes).ok()?;
        Some(Self(bytes))
    }
}

/// Lowercase hex, as `ai.consent_changed` records it.
impl fmt::Display for NoticeHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

/// Who receives the files, as the operator describes it: what an admin consents to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiProvider {
    pub id: AiProviderId,
    pub notice: NoticeHash,
}

/// Whether files of an organization may be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentState {
    /// Given for the current provider and notice.
    InForce,
    /// Given for another provider or notice: nothing is sent or shown until it is given again.
    Lapsed,
    /// Taken back by an admin.
    Withdrawn,
}

/// The withdrawal of a consent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Withdrawal {
    pub by: SubjectId,
    pub at: Timestamp,
}

/// An organization's consent (`tenant_ai`); an organization that never consented has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiConsent {
    pub tenant: TenantId,
    /// What was consented to.
    pub provider: AiProvider,
    pub given_by: SubjectId,
    pub given_at: Timestamp,
    pub withdrawn: Option<Withdrawal>,
    /// Since when `ai.sweep` has found another provider or notice configured.
    pub lapsed_at: Option<Timestamp>,
}

impl AiConsent {
    /// Where the consent stands while `current` is configured. Decided from what was consented
    /// to, not from `lapsed_at`, so a changed provider stops everything at once.
    pub fn state(&self, current: &AiProvider) -> ConsentState {
        if self.withdrawn.is_some() {
            ConsentState::Withdrawn
        } else if self.provider != *current {
            ConsentState::Lapsed
        } else {
            ConsentState::InForce
        }
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use uuid::Uuid;

    use super::*;

    const AT: Timestamp = datetime!(2026-12-22 12:00 UTC);

    fn provider(id: &str, notice: &str) -> AiProvider {
        AiProvider {
            id: AiProviderId::parse(id).unwrap(),
            notice: NoticeHash::of(notice),
        }
    }

    #[test]
    fn provider_ids_are_short_plain_names() {
        let longest = "a".repeat(AiProviderId::MAX_LEN);
        for id in ["gateway", "0", "amini-llm_v1.2", longest.as_str()] {
            assert_eq!(AiProviderId::parse(id).unwrap().as_str(), id);
        }
        let too_long = "a".repeat(AiProviderId::MAX_LEN + 1);
        for id in ["", "-a", ".a", "A", "a b", "é", "a\n", too_long.as_str()] {
            assert_eq!(AiProviderId::parse(id), Err(InvalidAiProviderId), "{id:?}");
        }
    }

    #[test]
    fn the_notice_is_hashed_byte_for_byte() {
        let hash = NoticeHash::of("abc");
        assert_eq!(
            hex::encode(hash.as_bytes()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(NoticeHash::from_bytes(*hash.as_bytes()), hash);
        assert_ne!(NoticeHash::of("abc "), hash);
    }

    #[test]
    fn a_consent_holds_for_its_provider_and_notice_until_withdrawn() {
        let given = AiConsent {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            provider: provider("gateway", "Kept nowhere."),
            given_by: SubjectId::new("admin"),
            given_at: AT,
            withdrawn: None,
            lapsed_at: None,
        };
        let withdrawn = AiConsent {
            withdrawn: Some(Withdrawal {
                by: SubjectId::new("admin"),
                at: AT,
            }),
            ..given.clone()
        };
        let restored = AiConsent {
            lapsed_at: Some(AT),
            ..given.clone()
        };
        let same = provider("gateway", "Kept nowhere.");
        let elsewhere = provider("other", "Kept nowhere.");
        let reworded = provider("gateway", "Kept for a day.");
        let cases = [
            (&given, &same, ConsentState::InForce, "unchanged"),
            (&given, &elsewhere, ConsentState::Lapsed, "another provider"),
            (&given, &reworded, ConsentState::Lapsed, "another notice"),
            (&withdrawn, &same, ConsentState::Withdrawn, "withdrawn"),
            (
                &withdrawn,
                &elsewhere,
                ConsentState::Withdrawn,
                "withdrawn, whatever is configured",
            ),
            (
                &restored,
                &same,
                ConsentState::InForce,
                "the operator changed it back before the next sweep",
            ),
        ];
        for (consent, current, expected, what) in cases {
            assert_eq!(consent.state(current), expected, "{what}");
        }
    }

    #[test]
    fn a_notice_hash_reads_back_from_its_hex() {
        let hash = NoticeHash::of("Kept nowhere.");
        let hex = hash.to_string();
        assert_eq!(NoticeHash::from_hex(&hex), Some(hash));
        assert_eq!(NoticeHash::from_hex(&hex.to_uppercase()), Some(hash));
        for bad in [
            "",
            &hex[1..],
            &format!("{hex}00"),
            &hex.replace(&hex[..1], "g"),
        ] {
            assert_eq!(NoticeHash::from_hex(bad), None, "{bad}");
        }
    }
}
