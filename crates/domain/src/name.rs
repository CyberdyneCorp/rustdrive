//! Node names and the restore-on-conflict suffix rule.
//!
//! Names compare byte for byte (case-sensitive, no Unicode normalization), so "Report" and
//! "report" are different siblings.

use std::fmt;

use crate::error::DomainError;

/// A valid node name: 1 to 255 bytes of UTF-8, no `/`, no control characters, not `.` or `..`,
/// and no leading or trailing whitespace.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeName(String);

impl NodeName {
    pub const MAX_BYTES: usize = 255;

    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        validate(&value)?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The first `"<stem> (n)<ext>"` for n = 1, 2, ... that `taken` rejects, as used when a
    /// restored node's name is taken. Files keep their extension last; folders and shortcuts
    /// get the suffix at the end. The stem is shortened if the result would exceed 255 bytes; an
    /// extension so long that no stem would remain is treated as part of the stem instead.
    #[must_use]
    pub fn first_free(&self, keep_extension: bool, taken: impl Fn(&NodeName) -> bool) -> NodeName {
        if !taken(self) {
            return self.clone();
        }
        let (stem, ext) = if keep_extension {
            split_extension(&self.0)
        } else {
            (self.0.as_str(), "")
        };
        (1..=u32::MAX)
            .map(|n| Self::suffixed(stem, ext, n))
            .find(|candidate| !taken(candidate))
            .unwrap_or_else(|| self.clone())
    }

    fn suffixed(stem: &str, ext: &str, n: u32) -> NodeName {
        let suffix = format!(" ({n}){ext}");
        let room = Self::MAX_BYTES.saturating_sub(suffix.len());
        let kept = truncate_at_char_boundary(stem, room).trim_end();
        if kept.is_empty() && !ext.is_empty() {
            // The extension leaves no room for the stem: suffix the whole name instead.
            return Self::suffixed(&format!("{stem}{ext}"), "", n);
        }
        let name = format!("{kept}{suffix}");
        debug_assert!(validate(&name).is_ok(), "suffixed name {name:?} is invalid");
        NodeName(name)
    }
}

impl fmt::Display for NodeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for NodeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeName({:?})", self.0)
    }
}

fn validate(value: &str) -> Result<(), DomainError> {
    if value.is_empty() {
        return Err(DomainError::InvalidName("must not be empty"));
    }
    if value.len() > NodeName::MAX_BYTES {
        return Err(DomainError::InvalidName("must be at most 255 bytes"));
    }
    if value == "." || value == ".." {
        return Err(DomainError::InvalidName("must not be `.` or `..`"));
    }
    if value.chars().any(|c| c == '/' || c.is_control()) {
        return Err(DomainError::InvalidName(
            "must not contain `/` or control characters",
        ));
    }
    if value.trim() != value {
        return Err(DomainError::InvalidName(
            "must not start or end with whitespace",
        ));
    }
    Ok(())
}

/// `"report.pdf"` → `("report", ".pdf")`; dot files and names without a dot have no extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

fn truncate_at_char_boundary(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> NodeName {
        NodeName::parse(s).unwrap()
    }

    #[test]
    fn accepts_ordinary_names() {
        for ok in ["Reports", "a.b.c", ".bashrc", "Relatório 2026", "x"] {
            assert!(NodeName::parse(ok).is_ok(), "{ok}");
        }
        assert!(NodeName::parse("é".repeat(127)).is_ok(), "254 bytes");
    }

    #[test]
    fn rejects_invalid_names() {
        let too_long = "a".repeat(256);
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "tab\there",
            "nul\0",
            " lead",
            "trail ",
            too_long.as_str(),
        ] {
            assert!(
                matches!(NodeName::parse(bad), Err(DomainError::InvalidName(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn free_name_is_kept() {
        let n = name("Report");
        assert_eq!(n.first_free(true, |_| false), n);
    }

    #[test]
    fn conflict_suffix_goes_before_a_file_extension() {
        let taken = [name("Report.pdf"), name("Report (1).pdf")];
        let free = name("Report.pdf").first_free(true, |c| taken.contains(c));
        assert_eq!(free.as_str(), "Report (2).pdf");
    }

    #[test]
    fn folders_and_dot_files_get_the_suffix_at_the_end() {
        let free = name("v1.2").first_free(false, |c| c.as_str() == "v1.2");
        assert_eq!(free.as_str(), "v1.2 (1)");
        let free = name(".env").first_free(true, |c| c.as_str() == ".env");
        assert_eq!(free.as_str(), ".env (1)");
    }

    #[test]
    fn suffixed_name_stays_within_the_byte_limit() {
        let long = name(&"é".repeat(127));
        let free = long.first_free(false, |c| c == &long);
        assert!(free.as_str().len() <= NodeName::MAX_BYTES);
        assert!(free.as_str().ends_with(" (1)"));
        assert!(NodeName::parse(free.as_str()).is_ok());
    }

    #[test]
    fn overlong_extension_is_suffixed_as_part_of_the_stem() {
        let long = name(&format!("a.{}", "x".repeat(253)));
        let free = long.first_free(true, |c| c == &long);
        assert!(NodeName::parse(free.as_str()).is_ok(), "{free:?}");
        assert!(free.as_str().starts_with("a.x"));
        assert!(free.as_str().ends_with(" (1)"));
    }
}
