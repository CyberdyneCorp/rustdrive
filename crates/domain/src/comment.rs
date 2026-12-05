//! Threaded comments on files (comments spec, design D-3.5, decision C7).
//!
//! A thread is its root comment plus one level of replies: a reply to a reply attaches to the
//! root ([`thread_of`]). Bodies are Markdown stored as given; clients render them as untrusted
//! Markdown, and events never carry them.

use std::collections::BTreeSet;

use crate::Timestamp;
use crate::annotation::{Anchor, Resolution};
use crate::error::DomainError;
use crate::ids::{CommentId, NodeId, SubjectId, TenantId};

/// Longest comment body, in characters.
pub const MAX_COMMENT_CHARS: usize = 10_000;
/// Most distinct users one comment may mention.
pub const MAX_MENTIONS: usize = 20;
/// Longest mentioned user ID, in characters.
pub const MAX_MENTION_CHARS: usize = 255;

/// A comment body: 1 to 10,000 characters of Markdown, not only whitespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentBody(String);

impl CommentBody {
    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(DomainError::InvalidComment(
                "a comment body cannot be empty",
            ));
        }
        if value.chars().count() > MAX_COMMENT_CHARS {
            return Err(DomainError::InvalidComment(
                "a comment body is at most 10,000 characters",
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The users the body mentions; see [`mentions`].
    pub fn mentions(&self) -> Result<Vec<SubjectId>, DomainError> {
        mentions(&self.0)
    }
}

/// Characters a mentioned user ID is made of.
fn is_mention_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-')
}

/// The distinct users `body` mentions, in order of first mention (decision C7).
///
/// A mention is `@` followed by 1 to 255 of `[A-Za-z0-9._:-]`, where the `@` starts the body
/// or follows a character outside that set (so `bob@example.com` mentions nobody). Trailing
/// `.` and `:` end a sentence rather than the ID and are dropped; a longer run is not a
/// mention. More than [`MAX_MENTIONS`] distinct users is 400 `invalid_request`. Whether each
/// user is a tenant member and a reader is the use case's check.
pub fn mentions(body: &str) -> Result<Vec<SubjectId>, DomainError> {
    let mut found: Vec<SubjectId> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut previous: Option<char> = None;
    for (at, c) in body.char_indices() {
        let starts = c == '@' && !previous.is_some_and(is_mention_char);
        previous = Some(c);
        if !starts {
            continue;
        }
        let rest = &body[at + 1..];
        let run_len: usize = rest
            .chars()
            .take_while(|c| is_mention_char(*c))
            .map(char::len_utf8)
            .sum();
        let id = rest[..run_len].trim_end_matches(['.', ':']);
        if (1..=MAX_MENTION_CHARS).contains(&id.len()) && seen.insert(id.to_owned()) {
            found.push(SubjectId::new(id));
        }
        if found.len() > MAX_MENTIONS {
            return Err(DomainError::TooManyMentions { max: MAX_MENTIONS });
        }
    }
    Ok(found)
}

/// A comment. A thread's root has `thread == id` and no parent; a reply names the root as both.
#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub id: CommentId,
    pub tenant: TenantId,
    pub node: NodeId,
    pub thread: CommentId,
    pub parent: Option<CommentId>,
    pub author: SubjectId,
    /// `None` once deleted: a deleted root with replies stays, shown as deleted.
    pub body: Option<CommentBody>,
    pub anchor: Option<Anchor>,
    pub mentions: Vec<SubjectId>,
    pub created_at: Timestamp,
    pub edited_at: Option<Timestamp>,
    pub deleted_at: Option<Timestamp>,
    /// Kept on the root: a thread is resolved or open as a whole.
    pub resolution: Option<Resolution>,
}

impl Comment {
    pub fn is_root(&self) -> bool {
        self.parent.is_none()
    }
}

/// The thread a reply to `parent` joins: the root of `parent`'s thread, so replies stay one
/// level deep.
pub fn thread_of(parent: &Comment) -> CommentId {
    parent.thread
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(body: &str) -> Vec<String> {
        mentions(body)
            .unwrap()
            .into_iter()
            .map(|s| s.as_str().to_owned())
            .collect()
    }

    #[test]
    fn bodies_are_non_empty_and_bounded() {
        assert!(CommentBody::parse("Looks good").is_ok());
        assert!(CommentBody::parse(" \n ").is_err());
        assert!(CommentBody::parse("é".repeat(MAX_COMMENT_CHARS)).is_ok());
        assert!(CommentBody::parse("x".repeat(MAX_COMMENT_CHARS + 1)).is_err());
    }

    #[test]
    fn mentions_are_distinct_ids_after_an_at_sign() {
        assert_eq!(
            ids("@alice please check with @bob-2 and @alice."),
            ["alice", "bob-2"]
        );
        assert_eq!(
            ids("(@0190a5e0-0000-7000-8000-000000000001)"),
            ["0190a5e0-0000-7000-8000-000000000001"]
        );
        assert_eq!(ids("cc @org:user.name: thanks"), ["org:user.name"]);
        assert_eq!(ids("mail bob@example.com"), Vec::<String>::new());
        assert_eq!(ids("@ alone, @@x, and @"), ["x"]);
        assert_eq!(ids(&format!("@{}", "a".repeat(256))), Vec::<String>::new());
        assert_eq!(ids(&format!("@{}", "a".repeat(255))).len(), 1);
        assert_eq!(ids("héllo @é"), Vec::<String>::new());
    }

    #[test]
    fn more_than_twenty_distinct_mentions_are_refused() {
        let twenty = (0..20)
            .map(|i| format!("@u{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(mentions(&twenty).unwrap().len(), 20);
        assert_eq!(mentions(&format!("{twenty} @u0 @u1")).unwrap().len(), 20);
        assert_eq!(
            mentions(&format!("{twenty} @u20")),
            Err(DomainError::TooManyMentions { max: 20 })
        );
    }

    #[test]
    fn a_reply_to_a_reply_joins_the_root() {
        let at = time::OffsetDateTime::UNIX_EPOCH;
        let root_id = CommentId::from_uuid(uuid::Uuid::from_u128(1));
        let root = Comment {
            id: root_id,
            tenant: TenantId::from_uuid(uuid::Uuid::from_u128(9)),
            node: NodeId::from_uuid(uuid::Uuid::from_u128(8)),
            thread: root_id,
            parent: None,
            author: SubjectId::new("alice"),
            body: Some(CommentBody::parse("root").unwrap()),
            anchor: None,
            mentions: Vec::new(),
            created_at: at,
            edited_at: None,
            deleted_at: None,
            resolution: None,
        };
        let reply = Comment {
            id: CommentId::from_uuid(uuid::Uuid::from_u128(2)),
            parent: Some(thread_of(&root)),
            ..root.clone()
        };
        assert!(root.is_root() && !reply.is_root());
        assert_eq!(thread_of(&reply), root_id);
    }
}
