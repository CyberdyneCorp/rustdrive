//! The preview's calls: `GET /v1/files/{id}?fields=...,metadata` for the details and metadata
//! namespaces, a ranged `GET /v1/files/{id}/content` for the text,
//! `GET /v1/files/{id}/thumbnail` for a reduced picture, `GET /v1/files/{id}/insights` for the AI
//! summary and `GET /v1/files/{id}/annotations`.

use rustdrive_client::types::annotations::{Anchor, Annotation, ListAnnotationsQuery};
use rustdrive_client::types::insights::InsightsProgress;
use rustdrive_client::types::{ErrorCode, MAX_PAGE_SIZE};
use rustdrive_client::{
    ByteRange, ByteStream, Client, DownloadOptions, InsightsAnswer as Wire, PartialFile, Thumbnail,
    collect_all,
};
use serde_json::Value;
use uuid::Uuid;

use crate::remote::{
    AnnotationRow, EntryKind, FileDetails, InsightsAnswer, MetadataDoc, RemoteError, RemoteResult,
    Summary, ThumbnailAnswer,
};

/// The properties the preview reads; `metadata` is an expansion returned only when named.
const DETAIL_FIELDS: &str = "id,name,kind,mimeType,size,hasThumbnail,metadata";

/// The most read of a thumbnail: a 512-pixel JPEG is far smaller, so a longer answer is cut and
/// then fails to decode rather than filling memory.
const THUMBNAIL_LIMIT: usize = 1024 * 1024;

pub async fn file_details(client: &Client, file: Uuid) -> RemoteResult<FileDetails> {
    let partial = client.get_file_fields(file, DETAIL_FIELDS).await?;
    details(file, &partial)
}

/// The first `limit` bytes of the current version, as text when they are UTF-8. At most
/// `limit` bytes are read even when the answer ignores the range (a proxy that drops `Range`).
pub async fn read_text(client: &Client, file: Uuid, limit: u64) -> RemoteResult<Option<String>> {
    if limit == 0 {
        return Ok(Some(String::new()));
    }
    let body = read_bytes(client, file, limit).await?;
    Ok(text(body, usize::try_from(limit).unwrap_or(usize::MAX)))
}

/// At most the first `limit` bytes of `file`, asked for as a range and cut here when the server
/// ignores it.
pub async fn read_bytes(client: &Client, file: Uuid, limit: u64) -> RemoteResult<Vec<u8>> {
    if limit == 0 {
        return Ok(Vec::new());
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
    read_capped(stream, usize::try_from(limit).unwrap_or(usize::MAX)).await
}

/// The thumbnail of `file`; 404 `no_thumbnail` is [`ThumbnailAnswer::None`].
pub async fn thumbnail(client: &Client, file: Uuid) -> RemoteResult<ThumbnailAnswer> {
    match client.file_thumbnail(file, None).await {
        Ok(Thumbnail::Ready(stream)) => Ok(ThumbnailAnswer::Ready(
            read_capped(stream, THUMBNAIL_LIMIT).await?,
        )),
        Ok(Thumbnail::Pending { retry_after }) => Ok(ThumbnailAnswer::Pending { retry_after }),
        Ok(Thumbnail::NotModified) => Err(protocol("a thumbnail answered 304 without a condition")),
        Err(error)
            if error
                .problem()
                .is_some_and(|p| p.code == ErrorCode::NoThumbnail) =>
        {
            Ok(ThumbnailAnswer::None)
        }
        Err(error) => Err(error.into()),
    }
}

/// The insights of `file`; 404 `no_insights` and `ai_off` are [`InsightsAnswer::None`].
pub async fn insights(client: &Client, file: Uuid) -> RemoteResult<InsightsAnswer> {
    match client.file_insights(file).await {
        Ok(Wire::Ready(insights)) => Ok(InsightsAnswer::Ready(Summary {
            text: insights.summary,
            truncated: insights.truncated,
            outdated: insights.outdated,
        })),
        Ok(Wire::Pending {
            progress,
            retry_after,
        }) => Ok(InsightsAnswer::Pending {
            waiting: progress == InsightsProgress::Waiting,
            retry_after,
        }),
        Err(error)
            if error
                .problem()
                .is_some_and(|p| matches!(p.code, ErrorCode::NoInsights | ErrorCode::AiOff)) =>
        {
            Ok(InsightsAnswer::None)
        }
        Err(error) => Err(error.into()),
    }
}

/// At most the first `limit` bytes of `stream`.
async fn read_capped(mut stream: ByteStream, limit: usize) -> RemoteResult<Vec<u8>> {
    let mut body = Vec::new();
    while body.len() < limit {
        let Some(chunk) = stream.chunk().await? else {
            break;
        };
        let room = limit - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    Ok(body)
}

/// `body` as text when it is UTF-8. A body cut at `limit` may end inside a character; that
/// incomplete tail is dropped rather than making a text file look binary.
fn text(body: Vec<u8>, limit: usize) -> Option<String> {
    let cut = body.len() >= limit;
    match String::from_utf8(body) {
        Ok(text) => Some(text),
        Err(error) if cut && error.utf8_error().error_len().is_none() => {
            let valid = error.utf8_error().valid_up_to();
            let mut bytes = error.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).ok()
        }
        Err(_) => None,
    }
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
        has_thumbnail: partial
            .get("hasThumbnail")
            .and_then(Value::as_bool)
            .unwrap_or(false),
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
            "hasThumbnail": true,
            "metadata": {"legal": {"status": "signed"}},
        }));
        let details = details(Uuid::nil(), &file).unwrap();
        assert!(details.has_thumbnail);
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

    /// Answers one request with `status`, the `headers` lines and `body`.
    async fn canned(status: &'static str, headers: &'static str, body: Vec<u8>) -> Client {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await;
            let head = format!(
                "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            // The client hangs up after its limit, so the rest may fail to send.
            let _ = socket.write_all(&body).await;
        });
        Client::new(&format!("http://{address}")).unwrap()
    }

    /// Answers one request with `200 OK` and `body`, whatever range it asked for.
    async fn ignoring_range(body: Vec<u8>) -> Client {
        canned("200 OK", "content-type: text/plain\r\n", body).await
    }

    fn problem(status: u16, code: &str) -> Vec<u8> {
        json!({"type": "about:blank", "title": code, "status": status, "code": code})
            .to_string()
            .into_bytes()
    }

    const PROBLEM: &str = "content-type: application/problem+json\r\n";

    #[tokio::test]
    async fn a_thumbnail_is_read_pending_or_none() {
        let jpeg = vec![0xff, 0xd8, 0xff, 0xe0];
        let ready = canned("200 OK", "content-type: image/jpeg\r\n", jpeg.clone()).await;
        assert_eq!(
            thumbnail(&ready, Uuid::nil()).await,
            Ok(ThumbnailAnswer::Ready(jpeg))
        );
        let pending = canned("202 Accepted", "retry-after: 3\r\n", Vec::new()).await;
        assert_eq!(
            thumbnail(&pending, Uuid::nil()).await,
            Ok(ThumbnailAnswer::Pending {
                retry_after: std::time::Duration::from_secs(3)
            })
        );
        let none = canned("404 Not Found", PROBLEM, problem(404, "no_thumbnail")).await;
        assert_eq!(
            thumbnail(&none, Uuid::nil()).await,
            Ok(ThumbnailAnswer::None)
        );
        let hidden = canned("404 Not Found", PROBLEM, problem(404, "not_found")).await;
        assert_eq!(
            thumbnail(&hidden, Uuid::nil()).await,
            Err(RemoteError::NotFound)
        );
    }

    #[tokio::test]
    async fn insights_are_read_pending_or_none() {
        const JSON: &str = "content-type: application/json\r\n";
        const PENDING: &str = "content-type: application/json\r\nretry-after: 60\r\n";
        let body = json!({
            "fileId": Uuid::nil(), "versionId": Uuid::nil(), "summary": "An invoice.",
            "language": "en", "suggestedLabels": [], "truncated": true, "outdated": false,
            "models": ["chat-v1"], "provider": "example", "madeAt": "2026-12-22T10:00:00Z",
        });
        let ready = canned("200 OK", JSON, body.to_string().into_bytes()).await;
        assert_eq!(
            insights(&ready, Uuid::nil()).await,
            Ok(InsightsAnswer::Ready(Summary {
                text: "An invoice.".into(),
                truncated: true,
                outdated: false,
            }))
        );
        for (state, waiting) in [("making", false), ("waiting", true)] {
            let body = json!({ "state": state }).to_string().into_bytes();
            let pending = canned("202 Accepted", PENDING, body).await;
            assert_eq!(
                insights(&pending, Uuid::nil()).await,
                Ok(InsightsAnswer::Pending {
                    waiting,
                    retry_after: std::time::Duration::from_secs(60)
                })
            );
        }
        for code in ["no_insights", "ai_off"] {
            let none = canned("404 Not Found", PROBLEM, problem(404, code)).await;
            assert_eq!(
                insights(&none, Uuid::nil()).await,
                Ok(InsightsAnswer::None),
                "{code}"
            );
        }
        let hidden = canned("404 Not Found", PROBLEM, problem(404, "not_found")).await;
        assert_eq!(
            insights(&hidden, Uuid::nil()).await,
            Err(RemoteError::NotFound)
        );
    }

    #[tokio::test]
    async fn a_thumbnail_longer_than_its_limit_is_cut() {
        let long = vec![0_u8; THUMBNAIL_LIMIT + 4096];
        let client = canned("200 OK", "content-type: image/jpeg\r\n", long).await;
        let Ok(ThumbnailAnswer::Ready(bytes)) = thumbnail(&client, Uuid::nil()).await else {
            panic!("a picture");
        };
        assert_eq!(bytes.len(), THUMBNAIL_LIMIT);
    }

    #[tokio::test]
    async fn read_text_stops_at_the_limit_when_the_range_is_ignored() {
        let client = ignoring_range(vec![b'a'; 4 * 1024 * 1024]).await;
        let text = read_text(&client, Uuid::nil(), 1024).await.unwrap();
        assert_eq!(text.map(|t| t.len()), Some(1024));
    }

    #[test]
    fn a_body_cut_inside_a_character_is_still_text() {
        let word = "café".as_bytes();
        let cut = word[..word.len() - 1].to_vec();
        assert_eq!(text(cut.clone(), cut.len()), Some("caf".into()));
        assert_eq!(text(word.to_vec(), 64), Some("café".into()));
        assert_eq!(text(cut, 64), None, "an incomplete end that was not cut");
        assert_eq!(text(vec![b'a', 0xff, b'b'], 3), None, "invalid inside");
    }

    #[test]
    fn a_folder_without_metadata_has_none() {
        let folder = partial(json!({"name": "docs", "kind": "folder", "size": 0}));
        let details = details(Uuid::nil(), &folder).unwrap();
        assert_eq!(details.kind, EntryKind::Folder);
        assert_eq!(details.metadata, []);
        assert!(!details.has_thumbnail, "absent is false");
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
