//! Namespaced metadata documents (design D-3.2, decisions C3 to C5).
//!
//! Every file and folder carries zero or more JSON objects, one per [`Namespace`]. Metadata
//! belongs to the node, not to a version: new versions, restores, renames and moves keep it, and
//! a copy duplicates it. Who may write a namespace is decided here, by the caller kind
//! ([`MetadataWriter`]), so every interface (REST, S3, WebDAV, MCP, hooks) obeys one rule.

use std::fmt;

use serde_json::{Map, Value};

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{NodeId, SubjectId, TenantId};

/// Largest serialized document, in bytes, unless `metadata.max_doc_bytes` lowers it.
pub const MAX_DOC_BYTES: usize = 64 * 1024;

/// Largest registered JSON Schema, in serialized (compact JSON) bytes: a larger one is 413
/// `payload_too_large` at registration.
pub const MAX_SCHEMA_BYTES: usize = 64 * 1024;

/// A metadata namespace: exactly two lowercase segments (`legal.contract`, `hook.exif`), each a
/// letter followed by letters, digits or `_`, at most 128 characters in total (decision C4).
///
/// Two segments keep `metadata.<namespace>.<key path>` unambiguous in the filter language: the
/// first two segments after `metadata.` are always the namespace.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Namespace(String);

impl Namespace {
    pub const MAX_CHARS: usize = 128;
    /// The virtual namespace label changes are reported under: never stored or returned as a
    /// document (decision C4).
    pub const SYSTEM_LABELS: &'static str = "system.labels";
    const HOOK: &'static str = "hook";
    const SYSTEM: &'static str = "system";

    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        if value.len() > Self::MAX_CHARS {
            return Err(DomainError::InvalidNamespace("at most 128 characters"));
        }
        let mut segments = value.split('.');
        let valid = matches!(
            (segments.next(), segments.next(), segments.next()),
            (Some(a), Some(b), None) if is_segment(a) && is_segment(b)
        );
        if !valid {
            return Err(DomainError::InvalidNamespace(
                "two dot-separated lowercase segments, each a letter followed by letters, digits \
                 or _",
            ));
        }
        Ok(Self(value))
    }

    /// The namespace of hook `hook`: `hook.<name>`.
    pub fn of_hook(hook: &HookName) -> Self {
        Self(format!("{}.{}", Self::HOOK, hook.0))
    }

    /// `system.labels`.
    pub fn system_labels() -> Self {
        Self(Self::SYSTEM_LABELS.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The first segment (`legal` in `legal.contract`).
    pub fn prefix(&self) -> &str {
        self.0.split_once('.').map_or(self.0.as_str(), |(a, _)| a)
    }

    /// The second segment (`contract` in `legal.contract`).
    pub fn name(&self) -> &str {
        self.0.split_once('.').map_or("", |(_, b)| b)
    }

    /// `system.labels`: label changes in events only, never a stored document.
    pub fn is_virtual(&self) -> bool {
        self.0 == Self::SYSTEM_LABELS
    }
}

impl fmt::Display for Namespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Namespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Namespace({:?})", self.0)
    }
}

/// A namespace segment: a lowercase letter, then lowercase letters, digits or `_`.
pub(crate) fn is_segment(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The name of an upload hook (phase 5); it owns namespace `hook.<name>`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HookName(String);

impl HookName {
    /// A name that makes `hook.<name>` a valid [`Namespace`].
    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        let fits = Namespace::HOOK.len() + 1 + value.len() <= Namespace::MAX_CHARS;
        if !fits || !is_segment(&value) {
            return Err(DomainError::InvalidNamespace(
                "a hook name is a lowercase letter followed by letters, digits or _",
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for HookName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HookName({:?})", self.0)
    }
}

/// Who writes a metadata document (decision C3). A use-case argument, never a
/// `RequestContext` field: REST always passes [`MetadataWriter::User`]; S3 and WebDAV (phase
/// 4a), MCP (phase 4b) and upload hooks (phase 5) pass theirs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MetadataWriter {
    /// A person, through any interface.
    User,
    /// An upload hook: writes only its own `hook.<name>`.
    Hook(HookName),
    /// Rustdrive itself.
    System,
    /// The S3 or WebDAV interface: writes only its own namespaces (decision C11 of D-4a.6).
    Protocol(Protocol),
}

/// A protocol interface that owns metadata namespaces: `s3.*` belongs to S3 (`s3.tags`,
/// `s3.meta`), `dav.*` to WebDAV (`dav.props`). Only that protocol writes them; everyone with
/// `read` reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    S3,
    Dav,
}

impl Protocol {
    pub const ALL: [Protocol; 2] = [Protocol::S3, Protocol::Dav];

    /// The namespace prefix the protocol owns.
    pub fn prefix(self) -> &'static str {
        match self {
            Protocol::S3 => "s3",
            Protocol::Dav => "dav",
        }
    }

    /// The protocol owning `namespace`, if any.
    pub fn owning(namespace: &Namespace) -> Option<Protocol> {
        Self::ALL
            .into_iter()
            .find(|p| p.prefix() == namespace.prefix())
    }
}

impl MetadataWriter {
    /// The namespace write rule, the one place it is decided:
    ///
    /// - `system.labels` is written by nobody: labels change through the label catalog;
    /// - `hook.<name>` only by `Hook(name)`;
    /// - other `system.*` namespaces only by `System`;
    /// - `s3.*` and `dav.*` only by their `Protocol` (and `System`); a protocol writes nothing
    ///   but its own;
    /// - every other namespace by `User` and `System`; a hook writes nothing but its own.
    ///
    /// Reading follows node access alone: every namespace is readable with `read`.
    pub fn may_write(&self, namespace: &Namespace) -> bool {
        if namespace.is_virtual() {
            return false;
        }
        if let Some(owner) = Protocol::owning(namespace) {
            return matches!(self, MetadataWriter::System)
                || matches!(self, MetadataWriter::Protocol(p) if *p == owner);
        }
        match (self, namespace.prefix()) {
            (MetadataWriter::Hook(hook), Namespace::HOOK) => hook.as_str() == namespace.name(),
            // A protocol writes nothing but its own namespaces (handled above).
            (MetadataWriter::Hook(_) | MetadataWriter::Protocol(_), _) | (_, Namespace::HOOK) => {
                false
            }
            (MetadataWriter::System, _) => true,
            (MetadataWriter::User, prefix) => prefix != Namespace::SYSTEM,
        }
    }

    /// [`Self::may_write`] as a `Result`: a namespace the writer does not own is
    /// [`DomainError::NamespaceNotWritable`] (403).
    pub fn ensure_may_write(&self, namespace: &Namespace) -> Result<(), DomainError> {
        if self.may_write(namespace) {
            Ok(())
        } else {
            Err(DomainError::NamespaceNotWritable)
        }
    }
}

/// A metadata document: a JSON object of at most `max_bytes` when serialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataDoc(Map<String, Value>);

impl MetadataDoc {
    /// Validates `value`: an object (400 otherwise) no larger than `max_bytes` (413).
    pub fn parse(value: Value, max_bytes: usize) -> Result<Self, DomainError> {
        let Value::Object(map) = value else {
            return Err(DomainError::InvalidDocument(
                "a metadata document is a JSON object",
            ));
        };
        let doc = Self(map);
        if doc.size() > max_bytes {
            return Err(DomainError::DocumentTooLarge { max: max_bytes });
        }
        Ok(doc)
    }

    /// The serialized size in bytes (compact JSON), which the limit applies to.
    pub fn size(&self) -> usize {
        serde_json::to_vec(&self.0).map_or(usize::MAX, |bytes| bytes.len())
    }

    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    pub fn into_value(self) -> Value {
        Value::Object(self.0)
    }

    /// This document with the RFC 7396 merge `patch` applied, validated again: a merge that
    /// grows past `max_bytes` is 413 and leaves the stored document as it was.
    pub fn merged(&self, patch: &Value, max_bytes: usize) -> Result<Self, DomainError> {
        let mut merged = Value::Object(self.0.clone());
        merge_patch(&mut merged, patch);
        Self::parse(merged, max_bytes)
    }

    /// The top-level keys whose values differ between `old` and `new` (absent counts as a
    /// value), sorted: what `metadata.updated` names, never the values themselves.
    pub fn changed_keys(old: Option<&MetadataDoc>, new: Option<&MetadataDoc>) -> Vec<String> {
        let empty = Map::new();
        let old = old.map_or(&empty, MetadataDoc::as_map);
        let new = new.map_or(&empty, MetadataDoc::as_map);
        let mut keys: Vec<String> = old
            .keys()
            .chain(new.keys())
            .filter(|k| old.get(*k) != new.get(*k))
            .cloned()
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }
}

/// RFC 7396 JSON Merge Patch: `null` removes a member, objects merge recursively, anything else
/// replaces the target.
pub fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(members) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    if let Value::Object(map) = target {
        for (key, value) in members {
            if value.is_null() {
                map.remove(key);
            } else {
                merge_patch(map.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
    }
}

/// A stored document of one node and namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataEntry {
    pub tenant: TenantId,
    pub node: NodeId,
    pub namespace: Namespace,
    pub doc: MetadataDoc,
    /// The schema version the document was validated against; `None` without a schema. A new
    /// schema version leaves it alone until the document is written again.
    pub schema_version: Option<u32>,
    /// Bumped on every write; the `ETag` derives from `(node, namespace, revision)` (C5).
    pub revision: u64,
    pub updated_by: SubjectId,
    pub updated_at: Timestamp,
}

/// One registered version of a namespace's JSON Schema (draft 2020-12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataSchema {
    pub tenant: TenantId,
    pub namespace: Namespace,
    /// 1 for the first registration, then one more per registration.
    pub version: u32,
    pub schema: Value,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ns(s: &str) -> Namespace {
        Namespace::parse(s).unwrap()
    }

    fn hook(s: &str) -> MetadataWriter {
        MetadataWriter::Hook(HookName::parse(s).unwrap())
    }

    #[test]
    fn namespaces_are_two_lowercase_segments() {
        for good in ["legal.contract", "ai.summary", "hook.exif", "a.b", "x1.y_2"] {
            assert_eq!(ns(good).as_str(), good);
        }
        let long = format!("a.{}", "b".repeat(127));
        for bad in [
            "legal",
            "legal.contract.v2",
            "Legal.contract",
            "legal.",
            ".contract",
            "1legal.contract",
            "legal._x",
            "legal-x.y",
            "",
            long.as_str(),
        ] {
            assert!(Namespace::parse(bad).is_err(), "{bad:?}");
        }
        assert_eq!(ns(&format!("a.{}", "b".repeat(126))).as_str().len(), 128);
        let n = ns("legal.contract");
        assert_eq!((n.prefix(), n.name()), ("legal", "contract"));
    }

    #[test]
    fn system_labels_is_virtual_and_written_by_nobody() {
        let labels = Namespace::system_labels();
        assert!(labels.is_virtual());
        assert_eq!(ns("system.labels"), labels);
        for writer in [MetadataWriter::User, MetadataWriter::System, hook("labels")] {
            assert!(!writer.may_write(&labels), "{writer:?}");
        }
    }

    #[test]
    fn protocol_namespaces_are_written_only_by_their_protocol() {
        let s3 = MetadataWriter::Protocol(Protocol::S3);
        let dav = MetadataWriter::Protocol(Protocol::Dav);
        let cases = [
            (&s3, "s3.tags", true),
            (&s3, "s3.meta", true),
            (&s3, "dav.props", false),
            (&s3, "legal.contract", false),
            (&s3, "system.audit", false),
            (&s3, "hook.exif", false),
            (&dav, "dav.props", true),
            (&dav, "s3.tags", false),
            (&dav, "legal.contract", false),
            (&MetadataWriter::User, "s3.tags", false),
            (&MetadataWriter::User, "dav.props", false),
            (&MetadataWriter::System, "s3.meta", true),
            (&hook("s3"), "s3.tags", false),
        ];
        for (writer, namespace, allowed) in cases {
            assert_eq!(
                writer.may_write(&ns(namespace)),
                allowed,
                "{writer:?} {namespace}"
            );
        }
        let err = MetadataWriter::User.ensure_may_write(&ns("dav.props"));
        assert_eq!(err, Err(DomainError::NamespaceNotWritable));
    }

    #[test]
    fn protocols_own_their_prefix() {
        assert_eq!(Protocol::owning(&ns("s3.tags")), Some(Protocol::S3));
        assert_eq!(Protocol::owning(&ns("dav.props")), Some(Protocol::Dav));
        assert_eq!(Protocol::owning(&ns("s3x.tags")), None);
        assert_eq!(Protocol::owning(&ns("legal.s3")), None);
    }

    #[test]
    fn the_namespace_write_rule() {
        let user = MetadataWriter::User;
        let system = MetadataWriter::System;
        let exif = hook("exif");
        let cases = [
            (&user, "legal.contract", true),
            (&user, "hook.exif", false),
            (&user, "system.audit", false),
            (&system, "system.audit", true),
            (&system, "legal.contract", true),
            (&system, "hook.exif", false),
            (&exif, "hook.exif", true),
            (&exif, "hook.ocr", false),
            (&exif, "legal.contract", false),
            (&exif, "system.audit", false),
        ];
        for (writer, namespace, allowed) in cases {
            assert_eq!(
                writer.may_write(&ns(namespace)),
                allowed,
                "{writer:?} {namespace}"
            );
            assert_eq!(
                writer.ensure_may_write(&ns(namespace)).is_ok(),
                allowed,
                "{writer:?} {namespace}"
            );
        }
        assert_eq!(
            Namespace::of_hook(&HookName::parse("exif").unwrap()),
            ns("hook.exif")
        );
        assert!(HookName::parse("Exif").is_err());
        assert!(HookName::parse("x".repeat(124)).is_err());
    }

    #[test]
    fn documents_are_objects_within_the_size_limit() {
        let doc = MetadataDoc::parse(json!({"status": "draft"}), MAX_DOC_BYTES).unwrap();
        assert_eq!(doc.size(), r#"{"status":"draft"}"#.len());
        assert!(matches!(
            MetadataDoc::parse(json!(["x"]), MAX_DOC_BYTES),
            Err(DomainError::InvalidDocument(_))
        ));
        let big = json!({"x": "y".repeat(70 * 1024)});
        assert_eq!(
            MetadataDoc::parse(big, MAX_DOC_BYTES),
            Err(DomainError::DocumentTooLarge { max: MAX_DOC_BYTES })
        );
    }

    #[test]
    fn merge_patch_follows_rfc_7396() {
        let doc = MetadataDoc::parse(
            json!({"status": "draft", "party": "Acme", "terms": {"a": 1, "b": 2}}),
            MAX_DOC_BYTES,
        )
        .unwrap();
        let patch = json!({"status": "signed", "signed_at": "2026-12-01", "terms": {"b": null}});
        let merged = doc.merged(&patch, MAX_DOC_BYTES).unwrap();
        assert_eq!(
            merged.into_value(),
            json!({"status": "signed", "party": "Acme", "signed_at": "2026-12-01", "terms": {"a": 1}})
        );
        // A patch that is not an object replaces the document, which then is no document.
        assert!(doc.merged(&json!("x"), MAX_DOC_BYTES).is_err());
        let grown = json!({"x": "y".repeat(70 * 1024)});
        assert!(matches!(
            doc.merged(&grown, MAX_DOC_BYTES),
            Err(DomainError::DocumentTooLarge { .. })
        ));
    }

    #[test]
    fn changed_keys_name_keys_not_values() {
        let old = MetadataDoc::parse(json!({"a": 1, "b": 2, "c": 3}), MAX_DOC_BYTES).unwrap();
        let new = MetadataDoc::parse(json!({"a": 1, "b": 5, "d": 4}), MAX_DOC_BYTES).unwrap();
        assert_eq!(
            MetadataDoc::changed_keys(Some(&old), Some(&new)),
            ["b", "c", "d"]
        );
        assert_eq!(MetadataDoc::changed_keys(None, Some(&old)), ["a", "b", "c"]);
        assert_eq!(MetadataDoc::changed_keys(Some(&old), None), ["a", "b", "c"]);
        assert_eq!(
            MetadataDoc::changed_keys(Some(&old), Some(&old)),
            Vec::<String>::new()
        );
    }
}
