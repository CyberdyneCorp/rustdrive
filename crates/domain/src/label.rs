//! The tenant's label catalog (labels spec). Labels attach to files and folders; they are
//! stored apart from metadata, and their changes are reported as `metadata.updated` events of
//! the virtual namespace `system.labels` (design D-3.2).

use std::fmt;

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{LabelId, SubjectId, TenantId};

/// A label name: 1 to 64 ASCII letters, digits, `-` and `_`. Names are unique per tenant,
/// compared case-insensitively ([`LabelName::key`]); the catalog keeps the spelling given.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LabelName(String);

impl LabelName {
    pub const MAX_CHARS: usize = 64;

    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        let valid = (1..=Self::MAX_CHARS).contains(&value.len())
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(DomainError::InvalidLabel(
                "a label name is 1 to 64 letters, digits, - or _",
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The lowercase form uniqueness and lookups compare: `Finance` and `finance` are one label.
    pub fn key(&self) -> String {
        self.0.to_ascii_lowercase()
    }

    /// Whether both name the same label.
    pub fn same_as(&self, other: &LabelName) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl fmt::Display for LabelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for LabelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LabelName({:?})", self.0)
    }
}

/// A label color: `#rrggbb`, stored lowercase.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LabelColor(String);

impl LabelColor {
    pub fn parse(value: &str) -> Result<Self, DomainError> {
        let valid = value.len() == 7
            && value.starts_with('#')
            && value[1..].chars().all(|c| c.is_ascii_hexdigit());
        if !valid {
            return Err(DomainError::InvalidLabel("a label color is #rrggbb"));
        }
        Ok(Self(value.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A label of the tenant's catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    pub id: LabelId,
    pub tenant: TenantId,
    pub name: LabelName,
    pub color: LabelColor,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_names_are_short_and_compare_case_insensitively() {
        for good in ["finance", "Q4-review", "a_b", &"x".repeat(64)] {
            assert_eq!(LabelName::parse(good).unwrap().as_str(), good);
        }
        for bad in ["", "two words", "é", "a.b", &"x".repeat(65)] {
            assert!(LabelName::parse(bad).is_err(), "{bad:?}");
        }
        let upper = LabelName::parse("Finance").unwrap();
        let lower = LabelName::parse("finance").unwrap();
        assert_ne!(upper, lower, "the spelling is kept");
        assert!(upper.same_as(&lower));
        assert_eq!(upper.key(), lower.key());
    }

    #[test]
    fn colors_are_hex_triplets_stored_lowercase() {
        assert_eq!(LabelColor::parse("#2E7D32").unwrap().as_str(), "#2e7d32");
        for bad in ["2e7d32", "#2e7d3", "#2e7d32f", "#gggggg", ""] {
            assert!(LabelColor::parse(bad).is_err(), "{bad:?}");
        }
    }
}
