//! Access keys and app passwords: credentials for protocols that cannot carry an OAuth token
//! (design D-4a.1, decisions C2, C12 and C16 of D-4a.6).
//!
//! A credential belongs to one user of one tenant and acts with that user's identity. Its key
//! ID is public (the S3 access key ID, the WebDAV Basic username); its secret is generated
//! here from random bytes the caller draws, shown once, and stored sealed (S3) or hashed
//! (WebDAV) by the adapter.

use std::fmt;

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{NodeId, SubjectId, TenantId};

/// What a credential is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CredentialKind {
    /// An S3 access key: key ID and a secret access key (`SigV4`).
    S3,
    /// A WebDAV app password: key ID as the Basic username, and the password.
    Webdav,
}

impl CredentialKind {
    pub const ALL: [CredentialKind; 2] = [CredentialKind::S3, CredentialKind::Webdav];

    pub fn as_str(self) -> &'static str {
        match self {
            CredentialKind::S3 => "s3",
            CredentialKind::Webdav => "webdav",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == value)
    }
}

/// RFC 4648 base32 alphabet, without padding: upper case, unambiguous in Basic usernames.
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Encodes `bytes` as unpadded base32 (5 bits per character).
fn base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 8 / 5 + 1);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(BASE32[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(BASE32[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

fn is_base32(s: &str) -> bool {
    s.bytes().all(|b| BASE32.contains(&b))
}

/// A credential's public identifier: `RDK` followed by 17 base32 characters (20 in total, the
/// length of an AWS access key ID). Unique across the deployment, since S3 and WebDAV requests
/// name no tenant.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyId(String);

impl KeyId {
    pub const PREFIX: &'static str = "RDK";
    /// Characters after the prefix.
    pub const RANDOM_CHARS: usize = 17;
    /// Random bytes [`Self::generate`] needs (88 bits, of which 85 are used).
    pub const RANDOM_BYTES: usize = 11;

    /// A new key ID from `random`, which the caller draws from a CSPRNG.
    pub fn generate(random: &[u8; Self::RANDOM_BYTES]) -> Self {
        let mut tail = base32(random);
        tail.truncate(Self::RANDOM_CHARS);
        Self(format!("{}{tail}", Self::PREFIX))
    }

    /// Checks the format only; whether the key exists is the store's business.
    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        let valid = value
            .strip_prefix(Self::PREFIX)
            .is_some_and(|tail| tail.len() == Self::RANDOM_CHARS && is_base32(tail));
        if valid {
            Ok(Self(value))
        } else {
            Err(DomainError::InvalidCredential(
                "a key ID is RDK followed by 17 base32 characters",
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyId({})", self.0)
    }
}

/// A credential's secret in clear, between generation and the one response that shows it.
/// Its `Debug` hides it, so it never reaches a log.
#[derive(Clone, PartialEq, Eq)]
pub struct CredentialSecret(String);

impl CredentialSecret {
    /// Random bytes an S3 secret needs: 25 bytes, 40 base32 characters (AWS secrets are 40).
    pub const S3_BYTES: usize = 25;
    /// Random bytes an app password needs: 20 bytes, 32 base32 characters.
    pub const APP_PASSWORD_BYTES: usize = 20;

    /// A 40-character S3 secret access key from `random`.
    pub fn s3(random: &[u8; Self::S3_BYTES]) -> Self {
        Self(base32(random))
    }

    /// A 32-character app password from `random`.
    pub fn app_password(random: &[u8; Self::APP_PASSWORD_BYTES]) -> Self {
        Self(base32(random))
    }

    /// Wraps a secret a client presented, for comparison.
    pub fn presented(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CredentialSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CredentialSecret(..)")
    }
}

/// A credential label: 1 to 100 characters, no control characters.
pub fn valid_label(label: &str) -> Result<(), DomainError> {
    let chars = label.chars().count();
    if !(1..=Credential::MAX_LABEL_CHARS).contains(&chars) || label.chars().any(char::is_control) {
        return Err(DomainError::InvalidCredential(
            "a label is 1 to 100 characters without control characters",
        ));
    }
    Ok(())
}

/// A stored credential, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credential {
    pub key_id: KeyId,
    pub tenant: TenantId,
    /// The user the credential acts as.
    pub subject: SubjectId,
    pub kind: CredentialKind,
    pub label: String,
    /// Refuses every write (decision C2: the `write` scope is withheld).
    pub read_only: bool,
    /// Limits the credential to this folder's subtree.
    pub root: Option<NodeId>,
    pub expires_at: Option<Timestamp>,
    pub created_at: Timestamp,
    /// Updated at most once a minute (decision C5).
    pub last_used_at: Option<Timestamp>,
}

impl Credential {
    pub const MAX_LABEL_CHARS: usize = 100;

    /// Whether the credential is past its expiry at `at`.
    pub fn is_expired(&self, at: Timestamp) -> bool {
        self.expires_at.is_some_and(|end| end <= at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_matches_rfc_4648_vectors() {
        assert_eq!(base32(b""), "");
        assert_eq!(base32(b"f"), "MY");
        assert_eq!(base32(b"foo"), "MZXW6");
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
    }

    #[test]
    fn generated_key_ids_parse_and_have_the_aws_length() {
        let id = KeyId::generate(&[0xA5; KeyId::RANDOM_BYTES]);
        assert_eq!(id.as_str().len(), 20);
        assert!(id.as_str().starts_with("RDK"));
        assert_eq!(KeyId::parse(id.as_str()).unwrap(), id);
    }

    #[test]
    fn malformed_key_ids_are_refused() {
        let long = format!("RDK{}", "A".repeat(18));
        for bad in [
            "",
            "RDK",
            "AKIAAAAAAAAAAAAAAAAA",
            "RDKaaaaaaaaaaaaaaaaa",
            "RDK1AAAAAAAAAAAAAAAA",
            long.as_str(),
        ] {
            assert!(KeyId::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn secrets_have_their_documented_lengths_and_hide_in_debug() {
        let s3 = CredentialSecret::s3(&[7; CredentialSecret::S3_BYTES]);
        assert_eq!(s3.expose().len(), 40);
        let password = CredentialSecret::app_password(&[9; CredentialSecret::APP_PASSWORD_BYTES]);
        assert_eq!(password.expose().len(), 32);
        assert!(is_base32(password.expose()));
        assert_eq!(format!("{password:?}"), "CredentialSecret(..)");
    }

    #[test]
    fn kinds_round_trip() {
        for kind in CredentialKind::ALL {
            assert_eq!(CredentialKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(CredentialKind::parse("ftp"), None);
    }

    #[test]
    fn labels_are_short_and_printable() {
        assert!(valid_label("laptop rclone").is_ok());
        assert!(valid_label(&"x".repeat(100)).is_ok());
        for bad in [String::new(), "x".repeat(101), "a\nb".to_owned()] {
            assert!(valid_label(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn expiry_is_inclusive_of_its_instant() {
        let at = time::OffsetDateTime::UNIX_EPOCH;
        let mut credential = Credential {
            key_id: KeyId::generate(&[1; KeyId::RANDOM_BYTES]),
            tenant: TenantId::from_uuid(uuid::Uuid::from_u128(1)),
            subject: SubjectId::new("alice"),
            kind: CredentialKind::S3,
            label: "ci".into(),
            read_only: false,
            root: None,
            expires_at: None,
            created_at: at,
            last_used_at: None,
        };
        assert!(!credential.is_expired(at));
        credential.expires_at = Some(at);
        assert!(credential.is_expired(at));
        assert!(!credential.is_expired(at - time::Duration::SECOND));
    }
}
