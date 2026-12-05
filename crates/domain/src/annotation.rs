//! Annotations: notes anchored to a place in one version of a file (annotations spec, design
//! D-3.5).
//!
//! An annotation records the version it was made on and outlives later versions; whether it
//! was made on the current one is computed on read. Annotations and comments attach to files
//! only (decision C7).

use serde_json::{Map, Value};

use crate::Timestamp;
use crate::error::{AnchorError, DomainError};
use crate::ids::{AnnotationId, NodeId, SubjectId, TenantId, VersionId};
use crate::node::{Node, NodeKind};

/// Slack for normalized coordinates that add up to 1 in decimal but not in binary floating
/// point (`0.7 + 0.3`).
const UNIT_EPSILON: f64 = 1e-9;

/// Where an annotation (or an anchored comment) points. Its JSON form is the architecture's:
///
/// ```json
/// {"type": "text_range", "start": 120, "end": 168}
/// {"type": "bbox", "page": 3, "x": 0.12, "y": 0.40, "w": 0.2, "h": 0.05}
/// {"type": "time_range", "start_ms": 5000, "end_ms": 9000}
/// ```
///
/// [`Anchor::parse`] validates it (each failure is 422 `invalid_anchor`); [`Anchor::to_json`]
/// writes the same form, which is also what `annotations.anchor` stores.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Anchor {
    /// Character offsets into the text, counted in Unicode code points (D-3.7 C17), `start <= end`.
    TextRange { start: u64, end: u64 },
    /// A box on a page (1 for single-page content such as images), in coordinates normalized
    /// to the page: `x`, `y` at least 0, `w`, `h` above 0, and the box inside the unit square.
    BBox {
        page: u32,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    /// A span of audio or video in milliseconds, `start_ms <= end_ms`.
    TimeRange { start_ms: u64, end_ms: u64 },
}

impl Anchor {
    pub const TEXT_RANGE: &'static str = "text_range";
    pub const BBOX: &'static str = "bbox";
    pub const TIME_RANGE: &'static str = "time_range";

    /// Parses and validates the JSON form. Unknown members are ignored.
    pub fn parse(value: &Value) -> Result<Self, AnchorError> {
        let Value::Object(map) = value else {
            return Err(AnchorError::NotAnObject);
        };
        let kind = field(map, "type")?
            .as_str()
            .ok_or(AnchorError::UnknownType)?;
        let anchor = match kind {
            Self::TEXT_RANGE => Anchor::TextRange {
                start: offset(map, "start")?,
                end: offset(map, "end")?,
            },
            Self::BBOX => Anchor::BBox {
                page: page(map)?,
                x: unit(map, "x")?,
                y: unit(map, "y")?,
                w: unit(map, "w")?,
                h: unit(map, "h")?,
            },
            Self::TIME_RANGE => Anchor::TimeRange {
                start_ms: offset(map, "start_ms")?,
                end_ms: offset(map, "end_ms")?,
            },
            _ => return Err(AnchorError::UnknownType),
        };
        anchor.validate()?;
        Ok(anchor)
    }

    /// The range rules: no reversed range, a non-empty box inside the unit square.
    pub fn validate(&self) -> Result<(), AnchorError> {
        match *self {
            Anchor::TextRange { start, end }
            | Anchor::TimeRange {
                start_ms: start,
                end_ms: end,
            } => {
                if end < start {
                    return Err(AnchorError::Reversed);
                }
            }
            Anchor::BBox { page, x, y, w, h } => {
                if page == 0 {
                    return Err(AnchorError::InvalidField("page"));
                }
                let inside = x + w <= 1.0 + UNIT_EPSILON && y + h <= 1.0 + UNIT_EPSILON;
                if w <= 0.0 || h <= 0.0 || !inside {
                    return Err(AnchorError::OutsideUnitSquare);
                }
            }
        }
        Ok(())
    }

    /// The anchor's `type`.
    pub fn kind(&self) -> &'static str {
        match self {
            Anchor::TextRange { .. } => Self::TEXT_RANGE,
            Anchor::BBox { .. } => Self::BBOX,
            Anchor::TimeRange { .. } => Self::TIME_RANGE,
        }
    }

    /// The JSON form [`Anchor::parse`] reads.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("type".into(), self.kind().into());
        match *self {
            Anchor::TextRange { start, end } => {
                map.insert("start".into(), start.into());
                map.insert("end".into(), end.into());
            }
            Anchor::BBox { page, x, y, w, h } => {
                map.insert("page".into(), page.into());
                for (k, v) in [("x", x), ("y", y), ("w", w), ("h", h)] {
                    map.insert(k.into(), v.into());
                }
            }
            Anchor::TimeRange { start_ms, end_ms } => {
                map.insert("start_ms".into(), start_ms.into());
                map.insert("end_ms".into(), end_ms.into());
            }
        }
        Value::Object(map)
    }
}

fn field<'a>(map: &'a Map<String, Value>, name: &'static str) -> Result<&'a Value, AnchorError> {
    map.get(name)
        .filter(|v| !v.is_null())
        .ok_or(AnchorError::MissingField(name))
}

/// A non-negative integer.
fn offset(map: &Map<String, Value>, name: &'static str) -> Result<u64, AnchorError> {
    field(map, name)?
        .as_u64()
        .ok_or(AnchorError::InvalidField(name))
}

fn page(map: &Map<String, Value>) -> Result<u32, AnchorError> {
    let page = offset(map, "page")?;
    u32::try_from(page).map_err(|_| AnchorError::InvalidField("page"))
}

/// A finite number between 0 and 1.
fn unit(map: &Map<String, Value>, name: &'static str) -> Result<f64, AnchorError> {
    let value = field(map, name)?
        .as_f64()
        .ok_or(AnchorError::InvalidField(name))?;
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(AnchorError::OutsideUnitSquare)
    }
}

/// Who resolved an annotation or a comment thread, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub by: SubjectId,
    pub at: Timestamp,
}

/// Largest annotation body, in serialized (compact JSON) bytes.
pub const MAX_ANNOTATION_BODY_BYTES: usize = 32 * 1024;

/// The client's annotation body (text, color, shape...): a JSON object of at most
/// [`MAX_ANNOTATION_BODY_BYTES`]. Anything else is 400, a larger one 413. Stored as given and
/// never in events.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationBody(Map<String, Value>);

impl AnnotationBody {
    pub fn parse(value: Value) -> Result<Self, DomainError> {
        let Value::Object(map) = value else {
            return Err(DomainError::InvalidAnnotationBody);
        };
        let size = serde_json::to_vec(&map).map_or(usize::MAX, |bytes| bytes.len());
        if size > MAX_ANNOTATION_BODY_BYTES {
            return Err(DomainError::AnnotationBodyTooLarge {
                max: MAX_ANNOTATION_BODY_BYTES,
            });
        }
        Ok(Self(map))
    }

    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    pub fn into_value(self) -> Value {
        Value::Object(self.0)
    }
}

/// An annotation on one version of a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    pub id: AnnotationId,
    pub tenant: TenantId,
    pub node: NodeId,
    /// The file's current version when the annotation was made. No foreign key: the annotation
    /// outlives a deleted version (decision C1).
    pub version: VersionId,
    pub anchor: Anchor,
    pub body: AnnotationBody,
    pub author: SubjectId,
    pub created_at: Timestamp,
    /// Set when the author edits the body.
    pub edited_at: Option<Timestamp>,
    pub resolution: Option<Resolution>,
}

impl Annotation {
    /// Whether it was made on `node`'s current version (computed on read, never stored).
    pub fn on_current_version(&self, node: &Node) -> bool {
        node.current_version == Some(self.version)
    }
}

/// Annotations and comments attach to files only: a folder or a shortcut is 400
/// `invalid_request` (decision C7).
pub fn ensure_annotatable(node: &Node) -> Result<(), DomainError> {
    match node.kind {
        NodeKind::File => Ok(()),
        NodeKind::Folder | NodeKind::Shortcut { .. } => Err(DomainError::NotAFile),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::node::tests::root;

    fn parse(v: &Value) -> Result<Anchor, AnchorError> {
        Anchor::parse(v)
    }

    #[test]
    fn each_anchor_type_parses_and_round_trips() {
        let cases = [
            json!({"type": "text_range", "start": 120, "end": 168}),
            json!({"type": "bbox", "page": 3, "x": 0.12, "y": 0.4, "w": 0.2, "h": 0.05}),
            json!({"type": "time_range", "start_ms": 1000, "end_ms": 5000}),
        ];
        for case in cases {
            let anchor = parse(&case).unwrap();
            assert_eq!(anchor.to_json(), case);
            assert_eq!(Some(anchor.kind()), case["type"].as_str());
        }
        assert_eq!(
            parse(&json!({"type": "bbox", "page": 3, "x": 0.12, "y": 0.4, "w": 0.2, "h": 0.05})),
            Ok(Anchor::BBox {
                page: 3,
                x: 0.12,
                y: 0.4,
                w: 0.2,
                h: 0.05
            })
        );
    }

    #[test]
    fn empty_ranges_and_full_page_boxes_are_valid() {
        assert!(parse(&json!({"type": "text_range", "start": 5, "end": 5})).is_ok());
        assert!(parse(&json!({"type": "bbox", "page": 1, "x": 0, "y": 0, "w": 1, "h": 1})).is_ok());
        assert!(
            parse(&json!({"type": "bbox", "page": 1, "x": 0.7, "y": 0.7, "w": 0.3, "h": 0.3}))
                .is_ok()
        );
    }

    #[test]
    fn every_invalid_anchor_is_rejected_with_its_reason() {
        use AnchorError as E;
        let cases = [
            (json!("bbox"), E::NotAnObject),
            (json!({"start": 1, "end": 2}), E::MissingField("type")),
            (json!({"type": "polygon"}), E::UnknownType),
            (json!({"type": 7}), E::UnknownType),
            (
                json!({"type": "text_range", "start": 1}),
                E::MissingField("end"),
            ),
            (
                json!({"type": "text_range", "start": null, "end": 2}),
                E::MissingField("start"),
            ),
            (
                json!({"type": "text_range", "start": -1, "end": 2}),
                E::InvalidField("start"),
            ),
            (
                json!({"type": "text_range", "start": 1.5, "end": 2}),
                E::InvalidField("start"),
            ),
            (
                json!({"type": "text_range", "start": "1", "end": 2}),
                E::InvalidField("start"),
            ),
            (
                json!({"type": "text_range", "start": 9, "end": 2}),
                E::Reversed,
            ),
            (
                json!({"type": "time_range", "start_ms": 5000, "end_ms": 1000}),
                E::Reversed,
            ),
            (
                json!({"type": "time_range", "start_ms": 5000}),
                E::MissingField("end_ms"),
            ),
            (
                json!({"type": "bbox", "x": 0, "y": 0, "w": 1, "h": 1}),
                E::MissingField("page"),
            ),
            (
                json!({"type": "bbox", "page": 0, "x": 0, "y": 0, "w": 1, "h": 1}),
                E::InvalidField("page"),
            ),
            (
                json!({"type": "bbox", "page": 1, "x": 0, "y": 0, "w": 1}),
                E::MissingField("h"),
            ),
            (
                json!({"type": "bbox", "page": 1, "x": "0", "y": 0, "w": 1, "h": 1}),
                E::InvalidField("x"),
            ),
            (
                json!({"type": "bbox", "page": 1, "x": -0.1, "y": 0, "w": 0.5, "h": 0.5}),
                E::OutsideUnitSquare,
            ),
            (
                json!({"type": "bbox", "page": 1, "x": 0.6, "y": 0, "w": 0.5, "h": 0.5}),
                E::OutsideUnitSquare,
            ),
            (
                json!({"type": "bbox", "page": 1, "x": 0, "y": 0.9, "w": 0.5, "h": 0.2}),
                E::OutsideUnitSquare,
            ),
            (
                json!({"type": "bbox", "page": 1, "x": 0, "y": 0, "w": 0, "h": 0.2}),
                E::OutsideUnitSquare,
            ),
            (
                json!({"type": "bbox", "page": 1, "x": 0, "y": 0, "w": 1.5, "h": 0.2}),
                E::OutsideUnitSquare,
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(parse(&input), Err(expected), "{input}");
        }
    }

    #[test]
    fn a_page_number_must_fit() {
        let huge = json!({"type": "bbox", "page": u64::MAX, "x": 0, "y": 0, "w": 1, "h": 1});
        assert_eq!(parse(&huge), Err(AnchorError::InvalidField("page")));
    }

    #[test]
    fn only_files_take_annotations() {
        let folder = root();
        assert_eq!(ensure_annotatable(&folder), Err(DomainError::NotAFile));
        let file = Node {
            kind: NodeKind::File,
            ..root()
        };
        assert_eq!(ensure_annotatable(&file), Ok(()));
        let shortcut = Node {
            kind: NodeKind::Shortcut { target: file.id },
            ..root()
        };
        assert_eq!(ensure_annotatable(&shortcut), Err(DomainError::NotAFile));
    }

    #[test]
    fn on_current_version_compares_with_the_node() {
        let v1 = VersionId::from_uuid(uuid::Uuid::from_u128(1));
        let v2 = VersionId::from_uuid(uuid::Uuid::from_u128(2));
        let mut file = Node {
            kind: NodeKind::File,
            current_version: Some(v1),
            ..root()
        };
        let annotation = Annotation {
            id: AnnotationId::from_uuid(uuid::Uuid::from_u128(3)),
            tenant: file.tenant,
            node: file.id,
            version: v1,
            anchor: Anchor::TextRange { start: 0, end: 1 },
            body: AnnotationBody::parse(json!({"text": "typo"})).unwrap(),
            author: SubjectId::new("alice"),
            created_at: file.created_at,
            edited_at: None,
            resolution: None,
        };
        assert!(annotation.on_current_version(&file));
        file.current_version = Some(v2);
        assert!(!annotation.on_current_version(&file));
    }

    #[test]
    fn a_body_is_an_object_of_at_most_32_kib() {
        let body = AnnotationBody::parse(json!({"text": "typo", "color": "#ff0"})).unwrap();
        assert_eq!(body.as_map()["text"], "typo");
        assert_eq!(body.into_value(), json!({"text": "typo", "color": "#ff0"}));
        for not_an_object in [json!("typo"), json!(["typo"]), json!(null), json!(1)] {
            assert_eq!(
                AnnotationBody::parse(not_an_object),
                Err(DomainError::InvalidAnnotationBody)
            );
        }
        // `{"t":"…"}` is 8 bytes of framing around the text.
        let fits = "x".repeat(MAX_ANNOTATION_BODY_BYTES - 8);
        assert!(AnnotationBody::parse(json!({ "t": fits })).is_ok());
        let over = "x".repeat(MAX_ANNOTATION_BODY_BYTES - 7);
        assert_eq!(
            AnnotationBody::parse(json!({ "t": over })),
            Err(DomainError::AnnotationBodyTooLarge {
                max: MAX_ANNOTATION_BODY_BYTES
            })
        );
    }
}
