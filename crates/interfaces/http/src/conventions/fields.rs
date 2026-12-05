//! `fields=` partial responses.
//!
//! `fields` is a comma-separated list of top-level property names of the resource
//! (`fields=id,name`). On a list response the selection applies to each item, and the list's own
//! properties (such as `nextPageToken`) are always kept. Names the resource does not have are
//! ignored; a malformed list answers 400. An absent or empty `fields`, or `*`, returns everything.
//!
//! Handlers keep their typed DTOs and filter at the edge:
//!
//! ```ignore
//! let fields = Fields::parse(query.fields.as_deref())?;
//! Ok(fields.respond(&file)?)            // one resource
//! Ok(fields.respond_items(&list, "files")?)  // a page of resources
//! ```

use std::collections::BTreeSet;

use axum::Json;
use rustdrive_application::{AppError, ErrorCode};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::ApiError;

/// Longest accepted `fields` value.
const MAX_LEN: usize = 1024;

/// A parsed `fields` parameter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fields(Option<BTreeSet<String>>);

impl Fields {
    /// Every property (no `fields` parameter).
    pub fn all() -> Self {
        Self(None)
    }

    /// Parses `fields`: 400 `invalid_request` unless it is a comma-separated list of names made
    /// of ASCII letters, digits and `_`.
    pub fn parse(raw: Option<&str>) -> Result<Self, ApiError> {
        let raw = raw.map_or("", str::trim);
        if raw.is_empty() || raw == "*" {
            return Ok(Self::all());
        }
        if raw.len() > MAX_LEN {
            return Err(malformed("`fields` is too long"));
        }
        raw.split(',')
            .map(str::trim)
            .map(|name| is_name(name).then(|| name.to_owned()))
            .collect::<Option<BTreeSet<_>>>()
            .map(|names| Self(Some(names)))
            .ok_or_else(|| malformed("`fields` must be a comma-separated list of property names"))
    }

    pub fn is_all(&self) -> bool {
        self.0.is_none()
    }

    /// Whether `fields` names `name` explicitly: an expansion (decision C10) is returned only
    /// then, never for an absent `fields` or `*`.
    pub fn names(&self, name: &str) -> bool {
        self.0.as_ref().is_some_and(|names| names.contains(name))
    }

    /// Keeps the selected properties of a JSON object; other values pass through unchanged.
    pub fn select(&self, value: Value) -> Value {
        match (&self.0, value) {
            (Some(names), Value::Object(object)) => Value::Object(keep(object, names)),
            (_, value) => value,
        }
    }

    /// Applies the selection to each element of the array at `items` (e.g. `files`), keeping
    /// every other property of the list object.
    pub fn select_items(&self, value: Value, items: &str) -> Value {
        let Value::Object(mut list) = value else {
            return value;
        };
        if let Some(Value::Array(elements)) = list.remove(items) {
            let selected = elements.into_iter().map(|e| self.select(e)).collect();
            list.insert(items.to_owned(), Value::Array(selected));
        }
        Value::Object(list)
    }

    /// `resource` serialized with only the selected properties.
    pub fn respond<T: Serialize>(&self, resource: &T) -> Result<Json<Value>, ApiError> {
        Ok(Json(self.select(to_value(resource)?)))
    }

    /// A list `resource` whose elements under `items` carry only the selected properties.
    pub fn respond_items<T: Serialize>(
        &self,
        resource: &T,
        items: &str,
    ) -> Result<Json<Value>, ApiError> {
        Ok(Json(self.select_items(to_value(resource)?, items)))
    }
}

fn keep(object: Map<String, Value>, names: &BTreeSet<String>) -> Map<String, Value> {
    object
        .into_iter()
        .filter(|(key, _)| names.contains(key))
        .collect()
}

fn is_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn malformed(detail: &'static str) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, detail)
}

fn to_value<T: Serialize>(resource: &T) -> Result<Value, ApiError> {
    serde_json::to_value(resource).map_err(|e| ApiError(AppError::internal(e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file() -> Value {
        json!({"id": "1", "name": "a.txt", "size": 3, "etag": "\"e\"", "parentId": null})
    }

    #[test]
    fn absent_empty_and_star_select_everything() {
        for raw in [None, Some(""), Some("  "), Some("*")] {
            let fields = Fields::parse(raw).unwrap();
            assert!(fields.is_all(), "{raw:?}");
            assert_eq!(fields.select(file()), file());
        }
    }

    #[test]
    fn selects_only_the_requested_properties() {
        let fields = Fields::parse(Some("id, name")).unwrap();
        assert_eq!(fields.select(file()), json!({"id": "1", "name": "a.txt"}));
    }

    #[test]
    fn null_properties_are_kept_when_requested_and_unknown_names_ignored() {
        let fields = Fields::parse(Some("parentId,nope")).unwrap();
        assert_eq!(fields.select(file()), json!({"parentId": null}));
    }

    #[test]
    fn expansions_are_named_only_explicitly() {
        assert!(!Fields::all().names("labels"));
        assert!(!Fields::parse(Some("*")).unwrap().names("labels"));
        let fields = Fields::parse(Some("id,labels")).unwrap();
        assert!(fields.names("labels"));
        assert!(!fields.names("metadata"));
    }

    #[test]
    fn malformed_lists_are_rejected() {
        let long = "a,".repeat(600);
        for raw in ["id,,name", "id,", "files(id)", "id name", "na-me", &long] {
            let err = Fields::parse(Some(raw)).unwrap_err();
            assert_eq!(err.code(), ErrorCode::InvalidRequest, "{raw:?}");
        }
    }

    #[test]
    fn lists_filter_each_item_and_keep_their_own_properties() {
        let list = json!({"files": [file(), file()], "nextPageToken": "t"});
        let fields = Fields::parse(Some("id")).unwrap();
        assert_eq!(
            fields.select_items(list, "files"),
            json!({"files": [{"id": "1"}, {"id": "1"}], "nextPageToken": "t"})
        );
    }

    #[test]
    fn non_objects_pass_through() {
        let fields = Fields::parse(Some("id")).unwrap();
        assert_eq!(fields.select(json!([1, 2])), json!([1, 2]));
        assert_eq!(fields.select_items(json!("x"), "files"), json!("x"));
    }

    #[test]
    fn typed_dtos_are_filtered_through_serde() {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Dto {
            id: u8,
            display_name: &'static str,
        }
        let fields = Fields::parse(Some("displayName")).unwrap();
        let Json(body) = fields
            .respond(&Dto {
                id: 1,
                display_name: "x",
            })
            .unwrap();
        assert_eq!(body, json!({"displayName": "x"}));
    }
}
