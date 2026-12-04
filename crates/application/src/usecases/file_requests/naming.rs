//! Who sent an upload, and the subfolder it lands in: `<name> <YYYY-MM-DD>` (file-requests
//! spec, "Uploads land in a per-uploader subfolder").

use rustdrive_domain::{NodeName, SubjectId, Timestamp};

use crate::context::RequestContext;
use crate::error::AppError;

/// Longest uploader name kept, in characters.
const MAX_NAME_CHARS: usize = 100;
/// What follows an anonymous uploader's name: it is whatever they typed.
const UNVERIFIED: &str = "(unverified)";
/// Longest uploader name kept, in bytes: the name, the marker and the date
/// (`" (unverified) YYYY-MM-DD"`) must fit in one node name, so a long multibyte name is
/// shortened here, before the body is read, rather than refused after it is stored.
const MAX_NAME_BYTES: usize = NodeName::MAX_BYTES - UNVERIFIED.len() - " ".len() * 2 - 10;

/// The uploader as the folder's users see them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Uploader {
    /// Their identity when signed in, else the name they gave, cleaned up.
    pub name: String,
    /// `None` for anonymous uploads.
    pub subject: Option<SubjectId>,
}

impl Uploader {
    /// A signed-in uploader is named from their identity and the name they send is ignored;
    /// an anonymous one must give a name.
    pub(super) fn of(
        caller: Option<&RequestContext>,
        given: Option<&str>,
    ) -> Result<Self, AppError> {
        if let Some(ctx) = caller {
            return Ok(Self {
                name: clean(ctx.subject.as_str()).unwrap_or_else(|| "user".to_owned()),
                subject: Some(ctx.subject.clone()),
            });
        }
        let name = given
            .and_then(clean)
            .ok_or_else(|| AppError::invalid("uploaderName is required without sign-in"))?;
        Ok(Self {
            name,
            subject: None,
        })
    }

    /// `<name> <YYYY-MM-DD>` for a signed-in uploader, `<name> (unverified) <YYYY-MM-DD>` for
    /// an anonymous one, so a typed name never lands in a signed-in user's folder.
    pub(super) fn folder_name(&self, at: Timestamp) -> Result<NodeName, AppError> {
        let date = at.date();
        let marker = if self.subject.is_some() {
            String::new()
        } else {
            format!(" {UNVERIFIED}")
        };
        Ok(NodeName::parse(format!("{}{marker} {date}", self.name))?)
    }
}

/// `name` without `/`, control characters and repeated whitespace, at most
/// [`MAX_NAME_CHARS`] characters and [`MAX_NAME_BYTES`] bytes; `None` when nothing is left.
fn clean(name: &str) -> Option<String> {
    let words: Vec<&str> = name
        .split(|c: char| c == '/' || c.is_control() || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .collect();
    let joined = words.join(" ");
    let end = joined
        .char_indices()
        .map(|(i, c)| i + c.len_utf8())
        .take(MAX_NAME_CHARS)
        .take_while(|&end| end <= MAX_NAME_BYTES)
        .last()
        .unwrap_or(0);
    let trimmed = joined[..end].trim();
    (!trimmed.is_empty() && trimmed != "." && trimmed != "..").then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    #[test]
    fn anonymous_names_are_cleaned_and_marked_unverified() {
        let at = datetime!(2026-12-03 10:00 UTC);
        let anon = Uploader::of(None, Some("  Ann\t/ Lee\n ")).unwrap();
        assert_eq!(anon.name, "Ann Lee");
        assert_eq!(
            anon.folder_name(at).unwrap().as_str(),
            "Ann Lee (unverified) 2026-12-03"
        );
        for missing in [None, Some(""), Some(" / \n"), Some("..")] {
            assert!(Uploader::of(None, missing).is_err(), "{missing:?}");
        }
        let long = "x".repeat(300);
        assert_eq!(
            Uploader::of(None, Some(&long)).unwrap().name.len(),
            MAX_NAME_CHARS
        );
    }

    #[test]
    fn a_long_multibyte_name_still_makes_a_folder_name() {
        let at = datetime!(2026-12-03 10:00 UTC);
        for unit in ["\u{6587}", "\u{1F600}", "e\u{301}"] {
            let long = unit.repeat(100);
            let anon = Uploader::of(None, Some(&long)).unwrap();
            assert!(anon.name.len() <= MAX_NAME_BYTES, "{unit}");
            assert!(long.starts_with(&anon.name), "cut on a char boundary");
            let folder = anon.folder_name(at).unwrap();
            assert!(folder.as_str().ends_with(" (unverified) 2026-12-03"));
        }
        let ctx = crate::fakes::FakeWorld::new().ctx(&"\u{1F600}".repeat(100));
        let signed = Uploader::of(Some(&ctx), None).unwrap();
        assert!(signed.folder_name(at).is_ok());
    }

    #[test]
    fn a_signed_in_uploader_is_named_from_their_identity() {
        let at = datetime!(2026-12-03 23:59 UTC);
        let ctx = crate::fakes::FakeWorld::new().ctx("bob@example.com");
        let signed = Uploader::of(Some(&ctx), Some("Mallory")).unwrap();
        assert_eq!(signed.subject, Some(SubjectId::new("bob@example.com")));
        assert_eq!(
            signed.folder_name(at).unwrap().as_str(),
            "bob@example.com 2026-12-03"
        );
    }
}
