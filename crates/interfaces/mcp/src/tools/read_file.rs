//! `read_file`: a text file's content in bounded chunks (decisions D-4b.3 and C7).
//!
//! - Reads go through the download use case (`locate` checks read access, `open` decrypts only
//!   the segments covering the range), so no read path skips authorization or integrity.
//! - Text means a text-like MIME type ([`is_text_mime`]) and a chunk that decodes as UTF-8.
//!   Anything else is a tool error carrying the file's metadata and none of its bytes.
//! - A call returns at most `mcp.read_chunk_bytes`, cut back to a UTF-8 character boundary,
//!   with `nextOffset` while content is left. A file above `mcp.read_max_file_bytes` is read
//!   only with an explicit `length`.

use futures::TryStreamExt as _;
use rustdrive_application::content::RangeSpec;
use rustdrive_application::metrics::{Interface, count_download};
use rustdrive_application::usecases::download::{self, FileContent};
use rustdrive_application::{AppError, ErrorCode, RequestContext, Services};
use rustdrive_domain::NodeId;
use serde::Serialize;
use serde_json::json;

use super::{NodeSummary, ToolResult, app_error, to_value};
use crate::McpState;
use crate::inputs::ReadFileInput;

/// A chunk of a text file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextChunk {
    pub text: String,
    /// Where the next chunk starts; `None` once the file is read to its end.
    pub next_offset: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadResult {
    file: NodeSummary,
    offset: u64,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<u64>,
}

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: ReadFileInput,
) -> ToolResult {
    let s = &state.services;
    let content = download::locate(s, ctx, NodeId::from_uuid(input.file_id), None)
        .await
        .map_err(|e| app_error(&e))?;
    let settings = &state.settings;
    if input.length.is_none() && content.size() > settings.read_max_file_bytes {
        return Err(refusal(
            ErrorCode::PayloadTooLarge,
            "the file is above the server's size limit; pass `offset` and `length`",
            &content,
        ));
    }
    let offset = input.offset.unwrap_or(0);
    let max = input
        .length
        .unwrap_or(settings.read_chunk_bytes)
        .min(settings.read_chunk_bytes);
    let chunk = read_text(s, &content, offset, max)
        .await
        .map_err(|e| app_error(&e))?
        .ok_or_else(|| binary(&content))?;
    to_value(&ReadResult {
        file: NodeSummary::of(&content.node),
        offset,
        text: chunk.text,
        next_offset: chunk.next_offset,
    })
}

/// At most `max` bytes of `content` from `offset`, cut back to a character boundary; `None`
/// when the content is not text. `invalid_request` for an offset past the end or inside a
/// character, or a `max` too small to hold the character at `offset`.
pub(crate) async fn read_text(
    s: &Services,
    content: &FileContent,
    offset: u64,
    max: u64,
) -> Result<Option<TextChunk>, AppError> {
    if !content
        .version
        .mime_type
        .split(';')
        .next()
        .is_some_and(is_text_mime)
    {
        return Ok(None);
    }
    let size = content.size();
    if offset > size {
        return Err(AppError::invalid("`offset` is past the end of the file"));
    }
    if max == 0 {
        return Err(AppError::invalid("`length` must be at least 1"));
    }
    let end = offset.saturating_add(max).min(size);
    if end == offset {
        return Ok(Some(TextChunk {
            text: String::new(),
            next_offset: None,
        }));
    }
    let bytes = read_bytes(s, content, offset, end).await?;
    if offset > 0 && bytes.first().is_some_and(|b| b & 0xC0 == 0x80) {
        return Err(AppError::invalid(
            "`offset` is inside a character; use 0 or a `nextOffset`",
        ));
    }
    let Some(len) = text_prefix(&bytes, end == size)? else {
        return Ok(None);
    };
    let next = offset + len as u64;
    let text = String::from_utf8_lossy(&bytes[..len]).into_owned();
    Ok(Some(TextChunk {
        text,
        next_offset: (next < size).then_some(next),
    }))
}

/// The plaintext bytes `start..end` (`end > start`), decrypted and verified.
async fn read_bytes(
    s: &Services,
    content: &FileContent,
    start: u64,
    end: u64,
) -> Result<Vec<u8>, AppError> {
    let range = RangeSpec::FromTo {
        start,
        end_inclusive: end - 1,
    };
    let opened = download::open(s, content, Some(range)).await?;
    count_download(Interface::Mcp, opened.body)
        .try_fold(Vec::new(), |mut acc, chunk| {
            acc.extend_from_slice(&chunk);
            std::future::ready(Ok(acc))
        })
        .await
}

/// How many leading bytes of `bytes` are whole UTF-8 characters: all of them, or fewer when
/// the chunk ends inside a character before the end of the file. `None` when the bytes are not
/// UTF-8 text.
fn text_prefix(bytes: &[u8], at_end: bool) -> Result<Option<usize>, AppError> {
    let Err(err) = std::str::from_utf8(bytes) else {
        return Ok(Some(bytes.len()));
    };
    // `error_len` is `None` only for a character cut off by the end of the chunk.
    match (err.error_len(), at_end, err.valid_up_to()) {
        (None, false, 0) => Err(AppError::invalid(
            "`length` is too small to hold one character",
        )),
        (None, false, valid) => Ok(Some(valid)),
        _ => Ok(None),
    }
}

/// Whether `mime` (without parameters) names text: `text/*`, JSON, XML, YAML or Markdown,
/// including the `+json` and `+xml` structured-syntax suffixes.
pub(crate) fn is_text_mime(mime: &str) -> bool {
    let mime = mime.trim().to_ascii_lowercase();
    let Some((kind, subtype)) = mime.split_once('/') else {
        return false;
    };
    kind == "text"
        || (kind == "application"
            && (matches!(
                subtype,
                "json" | "xml" | "yaml" | "x-yaml" | "markdown" | "x-markdown" | "x-ndjson"
            ) || subtype.ends_with("+json")
                || subtype.ends_with("+xml")))
}

/// The refusal of a binary file: its metadata, no bytes.
fn binary(content: &FileContent) -> rmcp::model::CallToolResult {
    refusal(
        ErrorCode::UnsupportedMediaType,
        "the file's content is binary and is not returned; only text files can be read",
        content,
    )
}

fn refusal(code: ErrorCode, detail: &str, content: &FileContent) -> rmcp::model::CallToolResult {
    rmcp::model::CallToolResult::structured_error(json!({
        "code": code.as_str(),
        "detail": detail,
        "file": NodeSummary::of(&content.node),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_types_are_text_and_others_are_not() {
        for mime in [
            "text/plain",
            "text/markdown",
            "TEXT/CSV",
            "application/json",
            "application/ld+json",
            "application/atom+xml",
            "application/yaml",
            "application/xml",
        ] {
            assert!(is_text_mime(mime), "{mime}");
        }
        for mime in [
            "image/png",
            "application/pdf",
            "application/octet-stream",
            "text",
        ] {
            assert!(!is_text_mime(mime), "{mime}");
        }
    }

    #[test]
    fn a_chunk_is_cut_back_to_a_character_boundary() {
        let text = "aé".as_bytes(); // 'é' is two bytes
        assert_eq!(text_prefix(&text[..2], false).ok(), Some(Some(1)));
        assert_eq!(text_prefix(text, true).ok(), Some(Some(3)));
        assert_eq!(
            text_prefix(&text[..2], true).ok(),
            Some(None),
            "cut at the end"
        );
    }

    #[test]
    fn invalid_bytes_are_binary_and_a_lone_partial_character_is_refused() {
        assert_eq!(
            text_prefix(&[0x89, b'P', b'N', b'G'], false).ok(),
            Some(None)
        );
        assert_eq!(text_prefix(b"a\0\xff", false).ok(), Some(None));
        let err = text_prefix(&"é".as_bytes()[..1], false).err();
        assert_eq!(err.map(|e| e.code()), Some(ErrorCode::InvalidRequest));
    }
}
