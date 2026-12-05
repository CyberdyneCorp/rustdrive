//! The preview's calls: `GET /v1/files/{id}?fields=...,metadata` for the details and metadata
//! namespaces, a ranged `GET /v1/files/{id}/content` for the text, and
//! `GET /v1/files/{id}/annotations`.

use rustdrive_client::types::MAX_PAGE_SIZE;
use rustdrive_client::types::annotations::{Anchor, Annotation, ListAnnotationsQuery};
use rustdrive_client::{ByteRange, Client, DownloadOptions, PartialFile, collect_all};
use serde_json::Value;
use uuid::Uuid;

use crate::remote::{
    AnnotationRow, EntryKind, FileDetails, MetadataDoc, RemoteError, RemoteResult,
};

/// The properties the preview reads; `metadata` is an expansion returned only when named.
const DETAIL_FIELDS: &str = "id,name,kind,mimeType,size,metadata";

pub async fn file_details(client: &Client, file: Uuid) -> RemoteResult<FileDetails> {
    let partial = client.get_file_fields(file, DETAIL_FIELDS).await?;
    details(file, &partial)
}

/// The first `limit` bytes of the current version, as text when they are UTF-8.
pub async fn read_text(client: &Client, file: Uuid, limit: u64) -> RemoteResult<Option<String>> {
    if limit == 0 {
        return Ok(Some(String::new()));
    }
    let options = DownloadOptions {
        range: Some(ByteRange::Span {
            first: 0,
            last: limit - 1,
        }),
        ..DownloadOptions::default()
    };
    let stream = client
        .download(file, &options)
        .await?
        .ok_or_else(|| protocol("a download answered 304 without a condition"))?;
    let bytes = stream.bytes().await?;
    Ok(String::from_utf8(bytes.to_vec()).ok())
}

pub async fn annotations(client: &Client, file: Uuid) -> RemoteResult<Vec<AnnotationRow>> {
    let all = collect_all(|page_token| {
        let query = ListAnnotationsQuery {
            page_size: Some(MAX_PAGE_SIZE),
            page_token,
            ..ListAnnotationsQuery::default()
        };
        async move { client.list_annotations(file, &query).await }
    })
    .await?;
    Ok(all.iter().map(annotation_row).collect())
}

fn details(id: Uuid, partial: &PartialFile) -> RemoteResult<FileDetails> {
    let name = partial
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| protocol("a file without a name"))?;
    let kind = match partial.get("kind").and_then(Value::as_str) {
        Some("file") => EntryKind::File,
        Some("folder") => EntryKind::Folder,
        Some("shortcut") => EntryKind::Shortcut,
        _ => return Err(protocol("a file of an unknown kind")),
    };
    Ok(FileDetails {
        id,
        name: name.to_owned(),
        kind,
        mime_type: partial
            .get("mimeType")
            .and_then(Value::as_str)
            .map(str::to_owned),
        size: partial.get("size").and_then(Value::as_u64).unwrap_or(0),
        metadata: metadata(partial.get("metadata")),
    })
}

/// Each namespace's document as indented JSON, by namespace name.
fn metadata(expansion: Option<&Value>) -> Vec<MetadataDoc> {
    let Some(namespaces) = expansion.and_then(Value::as_object) else {
        return Vec::new();
    };
    namespaces
        .iter()
        .map(|(namespace, doc)| MetadataDoc {
            namespace: namespace.clone(),
            json: serde_json::to_string_pretty(doc).unwrap_or_else(|_| doc.to_string()),
        })
        .collect()
}

fn annotation_row(annotation: &Annotation) -> AnnotationRow {
    let text = match annotation.body.get("text").and_then(Value::as_str) {
        Some(text) => text.to_owned(),
        None => annotation.body.to_string(),
    };
    AnnotationRow {
        author: annotation.author.clone(),
        anchor: anchor(&annotation.anchor),
        text,
        resolved: annotation.resolution.is_some(),
    }
}

fn anchor(anchor: &Anchor) -> String {
    match anchor {
        Anchor::TextRange { start, end } => format!("chars {start}-{end}"),
        Anchor::Bbox { page, .. } => format!("page {page}"),
        Anchor::TimeRange { start_ms, end_ms } => {
            format!("{}-{}", clock(*start_ms), clock(*end_ms))
        }
    }
}

/// Milliseconds as `m:ss`.
fn clock(ms: u64) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn protocol(message: &str) -> RemoteError {
    RemoteError::Protocol {
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::OffsetDateTime;

    use super::*;

    fn partial(value: Value) -> PartialFile {
        match value {
            Value::Object(map) => map,
            _ => unreachable!("an object"),
        }
    }

    #[test]
    fn details_read_the_partial_file_and_indent_each_namespace() {
        let file = partial(json!({
            "id": Uuid::nil(),
            "name": "contract.pdf",
            "kind": "file",
            "mimeType": "application/pdf",
            "size": 4096,
            "metadata": {"legal": {"status": "signed"}},
        }));
        let details = details(Uuid::nil(), &file).unwrap();
        assert_eq!(details.name, "contract.pdf");
        assert_eq!(details.kind, EntryKind::File);
        assert_eq!(details.mime_type.as_deref(), Some("application/pdf"));
        assert_eq!(details.size, 4096);
        assert_eq!(
            details.metadata,
            [MetadataDoc {
                namespace: "legal".into(),
                json: "{\n  \"status\": \"signed\"\n}".into(),
            }]
        );
    }

    #[test]
    fn a_folder_without_metadata_has_none() {
        let folder = partial(json!({"name": "docs", "kind": "folder", "size": 0}));
        let details = details(Uuid::nil(), &folder).unwrap();
        assert_eq!(details.kind, EntryKind::Folder);
        assert_eq!(details.metadata, []);
    }

    #[test]
    fn an_unusable_answer_is_a_protocol_error() {
        let nameless = partial(json!({"kind": "file"}));
        assert!(matches!(
            details(Uuid::nil(), &nameless),
            Err(RemoteError::Protocol { .. })
        ));
        let odd = partial(json!({"name": "x", "kind": "volume"}));
        assert!(matches!(
            details(Uuid::nil(), &odd),
            Err(RemoteError::Protocol { .. })
        ));
    }

    #[test]
    fn annotations_show_their_anchor_and_text() {
        let annotation = |anchor, body| Annotation {
            id: Uuid::nil(),
            file_id: Uuid::nil(),
            version_id: Uuid::nil(),
            on_current_version: true,
            anchor,
            body,
            author: "alice".into(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            edited_at: None,
            resolution: None,
        };
        let text = annotation_row(&annotation(
            Anchor::TextRange { start: 3, end: 9 },
            json!({"text": "fix wording"}),
        ));
        assert_eq!(
            (text.anchor.as_str(), text.text.as_str()),
            ("chars 3-9", "fix wording")
        );
        let page = annotation_row(&annotation(
            Anchor::Bbox {
                page: 2,
                x: 0.1,
                y: 0.1,
                w: 0.2,
                h: 0.2,
            },
            json!({"color": "red"}),
        ));
        assert_eq!(
            (page.anchor.as_str(), page.text.as_str()),
            ("page 2", "{\"color\":\"red\"}")
        );
        let time = Anchor::TimeRange {
            start_ms: 61_000,
            end_ms: 64_500,
        };
        assert_eq!(anchor(&time), "1:01-1:04");
    }
}
