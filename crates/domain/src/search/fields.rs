//! The field catalog of the filter language: which fields exist, the values they take and the
//! operators they accept.
//!
//! One table, [`FIELDS`], feeds the parser (W2-QUERY: names, operators, value kinds), the
//! Postgres compiler (which [`Field`] maps to which column) and the OpenAPI extension
//! `x-filter-fields` the web app's suggestions read. A field or operator added here appears in
//! all three.

use std::fmt;

use crate::error::DomainError;
use crate::label::LabelName;
use crate::metadata::Namespace;

use super::QueryError;

/// The fields a term can name, without their parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldName {
    Name,
    Mime,
    /// The node's creator (`created_by`, decision C9).
    Owner,
    /// The node's folder: `parent = "<folder id>"`.
    Parent,
    /// Anywhere below a folder: `under = "<folder id>"`.
    Under,
    Created,
    Modified,
    Size,
    /// `label:<name>`.
    Label,
    /// Starred by the caller.
    Starred,
    /// In the trash. Without this field a search leaves trashed nodes out.
    Trashed,
    /// `metadata.<namespace>.<key path>`.
    Metadata,
}

/// What a field's values are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueKind {
    /// A string.
    Text,
    /// A number (sizes are whole bytes).
    Number,
    /// An RFC 3339 timestamp, written as a string.
    Time,
    /// A node ID, written as a string.
    Node,
    /// A JSON scalar of a metadata document: string, number or boolean.
    Json,
    /// No value: the field alone is the test (`starred`, `trashed`, `label:<name>`).
    Flag,
}

impl ValueKind {
    /// The name `x-filter-fields` gives the kind.
    pub fn as_str(self) -> &'static str {
        match self {
            ValueKind::Text => "string",
            ValueKind::Number => "number",
            ValueKind::Time => "datetime",
            ValueKind::Node => "id",
            ValueKind::Json => "json",
            ValueKind::Flag => "flag",
        }
    }
}

/// An operator, as written in a query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Operator {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// `~`: case-insensitive substring.
    Contains,
    /// `in [v1, v2, ...]`.
    In,
    /// `exists`: the key is present in the document.
    Exists,
}

impl Operator {
    pub const ALL: [Operator; 9] = [
        Operator::Eq,
        Operator::Ne,
        Operator::Lt,
        Operator::Le,
        Operator::Gt,
        Operator::Ge,
        Operator::Contains,
        Operator::In,
        Operator::Exists,
    ];

    /// The token: `=`, `!=`, `<`, `<=`, `>`, `>=`, `~`, `in`, `exists`.
    pub fn token(self) -> &'static str {
        match self {
            Operator::Eq => "=",
            Operator::Ne => "!=",
            Operator::Lt => "<",
            Operator::Le => "<=",
            Operator::Gt => ">",
            Operator::Ge => ">=",
            Operator::Contains => "~",
            Operator::In => "in",
            Operator::Exists => "exists",
        }
    }

    pub fn from_token(token: &str) -> Option<Operator> {
        Self::ALL.into_iter().find(|op| op.token() == token)
    }
}

/// The boolean keywords, upper case as written.
pub const KEYWORDS: [&str; 3] = ["AND", "OR", "NOT"];

const EQUALITY: &[Operator] = &[Operator::Eq, Operator::Ne, Operator::In];
const TEXT: &[Operator] = &[Operator::Eq, Operator::Ne, Operator::Contains, Operator::In];
const ORDERED: &[Operator] = &[
    Operator::Eq,
    Operator::Ne,
    Operator::Lt,
    Operator::Le,
    Operator::Gt,
    Operator::Ge,
];
const NODE: &[Operator] = &[Operator::Eq];
const JSON: &[Operator] = &[
    Operator::Eq,
    Operator::Ne,
    Operator::Lt,
    Operator::Le,
    Operator::Gt,
    Operator::Ge,
    Operator::In,
    Operator::Exists,
];

/// One field of the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldSpec {
    pub name: FieldName,
    /// How the field is written; `<...>` marks a parameter.
    pub syntax: &'static str,
    pub value: ValueKind,
    /// Accepted operators; empty for flags.
    pub operators: &'static [Operator],
    pub description: &'static str,
    pub example: &'static str,
}

impl FieldSpec {
    pub fn accepts(&self, op: Operator) -> bool {
        self.operators.contains(&op)
    }
}

/// Every field, in the order suggestions list them.
pub const FIELDS: [FieldSpec; 12] = [
    FieldSpec {
        name: FieldName::Name,
        syntax: "name",
        value: ValueKind::Text,
        operators: TEXT,
        description: "The file or folder name; `~` matches a case-insensitive substring",
        example: r#"name ~ "q4""#,
    },
    FieldSpec {
        name: FieldName::Mime,
        syntax: "mime",
        value: ValueKind::Text,
        operators: TEXT,
        description: "The MIME type of the current version",
        example: r#"mime ~ "image/""#,
    },
    FieldSpec {
        name: FieldName::Owner,
        syntax: "owner",
        value: ValueKind::Text,
        operators: EQUALITY,
        description: "The user who created the node",
        example: r#"owner = "alice""#,
    },
    FieldSpec {
        name: FieldName::Parent,
        syntax: "parent",
        value: ValueKind::Node,
        operators: NODE,
        description: "Direct children of a folder",
        example: r#"parent = "0190a5e0-0000-7000-8000-000000000001""#,
    },
    FieldSpec {
        name: FieldName::Under,
        syntax: "under",
        value: ValueKind::Node,
        operators: NODE,
        description: "Anywhere below a folder",
        example: r#"under = "0190a5e0-0000-7000-8000-000000000001""#,
    },
    FieldSpec {
        name: FieldName::Created,
        syntax: "created",
        value: ValueKind::Time,
        operators: ORDERED,
        description: "When the node was created (RFC 3339)",
        example: r#"created >= "2026-10-01T00:00:00Z""#,
    },
    FieldSpec {
        name: FieldName::Modified,
        syntax: "modified",
        value: ValueKind::Time,
        operators: ORDERED,
        description: "When the node last changed (RFC 3339)",
        example: r#"modified < "2026-12-01T00:00:00Z""#,
    },
    FieldSpec {
        name: FieldName::Size,
        syntax: "size",
        value: ValueKind::Number,
        operators: ORDERED,
        description: "Size of the current version in bytes",
        example: "size < 1048576",
    },
    FieldSpec {
        name: FieldName::Label,
        syntax: "label:<name>",
        value: ValueKind::Flag,
        operators: &[],
        description: "Carries the label (case-insensitive)",
        example: "label:finance",
    },
    FieldSpec {
        name: FieldName::Starred,
        syntax: "starred",
        value: ValueKind::Flag,
        operators: &[],
        description: "Starred by the caller",
        example: "starred",
    },
    FieldSpec {
        name: FieldName::Trashed,
        syntax: "trashed",
        value: ValueKind::Flag,
        operators: &[],
        description: "In the trash; without this field trashed nodes are left out",
        example: "trashed",
    },
    FieldSpec {
        name: FieldName::Metadata,
        syntax: "metadata.<namespace>.<key path>",
        value: ValueKind::Json,
        operators: JSON,
        description: "A value in a metadata document; the namespace is the first two segments",
        example: r#"metadata.legal.contract.status = "signed""#,
    },
];

impl FieldName {
    /// The field's name without its parameters: `label`, `metadata`, `size`.
    pub fn as_str(self) -> &'static str {
        match self {
            FieldName::Name => "name",
            FieldName::Mime => "mime",
            FieldName::Owner => "owner",
            FieldName::Parent => "parent",
            FieldName::Under => "under",
            FieldName::Created => "created",
            FieldName::Modified => "modified",
            FieldName::Size => "size",
            FieldName::Label => "label",
            FieldName::Starred => "starred",
            FieldName::Trashed => "trashed",
            FieldName::Metadata => "metadata",
        }
    }

    /// The catalog entry. [`FIELDS`] lists the fields in declaration order, so the
    /// discriminant is the index (a unit test holds the two together).
    pub fn spec(self) -> &'static FieldSpec {
        &FIELDS[self as usize]
    }
}

/// A key path inside a metadata document: one or more segments of `[a-z0-9_]+`, joined by `.`
/// when written (`metadata.legal.contract.terms.value` has path `terms.value`). The compiler
/// binds the segments as one `text[]` parameter for `#>>`, never as SQL text (design D-3.3).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyPath(Vec<String>);

impl KeyPath {
    /// Most segments a key path may have.
    pub const MAX_SEGMENTS: usize = 16;

    /// Parses `a.b.c`.
    pub fn parse(value: &str) -> Result<Self, DomainError> {
        let segments: Vec<String> = value.split('.').map(str::to_owned).collect();
        Self::from_segments(segments)
    }

    pub fn from_segments(segments: Vec<String>) -> Result<Self, DomainError> {
        let valid = (1..=Self::MAX_SEGMENTS).contains(&segments.len())
            && segments.iter().all(|s| is_key_segment(s));
        if !valid {
            return Err(DomainError::InvalidKeyPath);
        }
        Ok(Self(segments))
    }

    pub fn segments(&self) -> &[String] {
        &self.0
    }
}

impl fmt::Display for KeyPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join("."))
    }
}

impl fmt::Debug for KeyPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyPath({self})")
    }
}

fn is_key_segment(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A field a term tests, with its parameters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Field {
    Name,
    Mime,
    Owner,
    Parent,
    Under,
    Created,
    Modified,
    Size,
    Label(LabelName),
    Starred,
    Trashed,
    /// A value at `key` in the node's document of `namespace`.
    Metadata {
        namespace: Namespace,
        key: KeyPath,
    },
}

impl Field {
    /// The prefix of metadata fields.
    pub const METADATA_PREFIX: &'static str = "metadata.";

    pub fn name(&self) -> FieldName {
        match self {
            Field::Name => FieldName::Name,
            Field::Mime => FieldName::Mime,
            Field::Owner => FieldName::Owner,
            Field::Parent => FieldName::Parent,
            Field::Under => FieldName::Under,
            Field::Created => FieldName::Created,
            Field::Modified => FieldName::Modified,
            Field::Size => FieldName::Size,
            Field::Label(_) => FieldName::Label,
            Field::Starred => FieldName::Starred,
            Field::Trashed => FieldName::Trashed,
            Field::Metadata { .. } => FieldName::Metadata,
        }
    }

    pub fn spec(&self) -> &'static FieldSpec {
        self.name().spec()
    }

    /// [`Field::from_ident`] for the parser: a failure is a [`QueryError`] at `offset`, the
    /// term's start, so it answers 400 `invalid_query` with that offset.
    pub fn parse_at(ident: &str, offset: usize) -> Result<Field, QueryError> {
        Self::from_ident(ident).map_err(|e| QueryError::new(offset, e.to_string()))
    }

    /// [`Field::label`] for the parser: a failure is a [`QueryError`] at `offset`.
    pub fn label_at(name: &str, offset: usize) -> Result<Field, QueryError> {
        Self::label(name).map_err(|e| QueryError::new(offset, e.to_string()))
    }

    /// The field an identifier names: a plain field (`name`, `modified`, ...) or
    /// `metadata.<a>.<b>.<key path>`. `label:<name>` is its own syntax; see [`Field::label`].
    ///
    /// The error is a [`DomainError`], which maps to 400 `invalid_request` without an offset:
    /// the parser uses [`Field::parse_at`] instead, which points at the term.
    pub fn from_ident(ident: &str) -> Result<Field, DomainError> {
        if let Some(rest) = ident.strip_prefix(Self::METADATA_PREFIX) {
            return Self::metadata(rest);
        }
        let plain = match ident {
            "name" => Field::Name,
            "mime" => Field::Mime,
            "owner" => Field::Owner,
            "parent" => Field::Parent,
            "under" => Field::Under,
            "created" => Field::Created,
            "modified" => Field::Modified,
            "size" => Field::Size,
            "starred" => Field::Starred,
            "trashed" => Field::Trashed,
            _ => return Err(DomainError::UnknownField),
        };
        Ok(plain)
    }

    /// `label:<name>`. The parser uses [`Field::label_at`], whose error carries an offset.
    pub fn label(name: &str) -> Result<Field, DomainError> {
        Ok(Field::Label(LabelName::parse(name)?))
    }

    /// `<a>.<b>.<key path>`: the namespace is the first two segments (decision C4).
    fn metadata(path: &str) -> Result<Field, DomainError> {
        let mut parts = path.splitn(3, '.');
        let (Some(a), Some(b), Some(key)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(DomainError::InvalidKeyPath);
        };
        Ok(Field::Metadata {
            namespace: Namespace::parse(format!("{a}.{b}"))?,
            key: KeyPath::parse(key)?,
        })
    }
}

impl fmt::Display for Field {
    /// The field as written in a query, so a printed query parses back to the same field.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Field::Label(name) => write!(f, "label:{name}"),
            Field::Metadata { namespace, key } => {
                write!(f, "{}{namespace}.{key}", Self::METADATA_PREFIX)
            }
            other => f.write_str(other.spec().syntax),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_has_one_entry_per_field_name() {
        let mut names: Vec<FieldName> = FIELDS.iter().map(|f| f.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), FIELDS.len());
        for spec in &FIELDS {
            assert_eq!(spec.name.spec(), spec);
            assert_eq!(spec.value == ValueKind::Flag, spec.operators.is_empty());
            assert!(
                spec.syntax.starts_with(spec.name.as_str()),
                "{}",
                spec.syntax
            );
        }
    }

    #[test]
    fn operator_tokens_round_trip() {
        for op in Operator::ALL {
            assert_eq!(Operator::from_token(op.token()), Some(op));
        }
        assert_eq!(Operator::from_token("=="), None);
    }

    #[test]
    fn identifiers_name_fields() {
        assert_eq!(Field::from_ident("modified"), Ok(Field::Modified));
        assert_eq!(Field::from_ident("Name"), Err(DomainError::UnknownField));
        assert_eq!(Field::from_ident("label"), Err(DomainError::UnknownField));
        let field = Field::from_ident("metadata.legal.contract.terms.value").unwrap();
        let Field::Metadata { namespace, key } = &field else {
            panic!("{field:?}");
        };
        assert_eq!(namespace.as_str(), "legal.contract");
        assert_eq!(key.segments(), ["terms", "value"]);
        assert_eq!(field.to_string(), "metadata.legal.contract.terms.value");
        assert_eq!(field.name(), FieldName::Metadata);
    }

    #[test]
    fn metadata_fields_need_a_namespace_and_a_key_path() {
        for bad in [
            "metadata.legal",
            "metadata.legal.contract",
            "metadata.legal.contract.",
            "metadata.Legal.contract.status",
            "metadata.legal.contract.Status",
            "metadata.legal.contract.a..b",
            "metadata.legal.contract.a-b",
        ] {
            assert!(Field::from_ident(bad).is_err(), "{bad}");
        }
        assert!(Field::from_ident("metadata.legal.contract.0").is_ok());
        let deep = vec!["a"; 17].join(".");
        assert!(Field::from_ident(&format!("metadata.legal.contract.{deep}")).is_err());
    }

    #[test]
    fn plain_fields_and_labels_print_as_written() {
        for spec in FIELDS.iter().filter(|s| !s.syntax.contains('<')) {
            let field = Field::from_ident(spec.syntax).unwrap();
            assert_eq!(field.to_string(), spec.syntax);
            assert_eq!(field.spec(), spec);
        }
        let label = Field::label("finance").unwrap();
        assert_eq!(label.to_string(), "label:finance");
        assert!(Field::label("two words").is_err());
    }

    #[test]
    fn the_parser_helpers_point_at_the_term() {
        assert_eq!(Field::parse_at("size", 3), Ok(Field::Size));
        let unknown = Field::parse_at("colour", 12).unwrap_err();
        assert_eq!(unknown.offset, 12);
        assert_eq!(unknown.message, DomainError::UnknownField.to_string());
        let key = Field::parse_at("metadata.legal.contract.A", 7).unwrap_err();
        assert_eq!(key.offset, 7);
        assert_eq!(key.message, DomainError::InvalidKeyPath.to_string());
        assert!(Field::label_at("finance", 0).is_ok());
        assert_eq!(Field::label_at("two words", 30).unwrap_err().offset, 30);
    }
}
