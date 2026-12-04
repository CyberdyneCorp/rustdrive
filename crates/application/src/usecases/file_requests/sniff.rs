//! Content sniffing: an upload's type comes from its first bytes, not from the client
//! (file-requests spec, "Request limits are enforced").

use bytes::{Bytes, BytesMut};
use futures::StreamExt;

use crate::error::AppError;
use crate::ports::blob_store::ByteStream;

/// Bytes read before deciding the type (design D-2.7).
pub(super) const SNIFF_BYTES: usize = 4096;

const OCTET_STREAM: &str = "application/octet-stream";
const PLAIN_TEXT: &str = "text/plain";

/// The content's type, and the whole body again with the bytes read for sniffing put back.
pub(super) async fn sniff(
    mut body: ByteStream,
    declared: Option<&str>,
) -> Result<(String, ByteStream), AppError> {
    let mut head = BytesMut::new();
    while head.len() < SNIFF_BYTES {
        match body.next().await {
            Some(chunk) => head.extend_from_slice(&chunk?),
            None => break,
        }
    }
    let head = head.freeze();
    let mime = content_type(&head, declared);
    let rest: ByteStream = Box::pin(futures::stream::iter([Ok::<Bytes, _>(head)]).chain(body));
    Ok((mime, rest))
}

/// The type of content starting with `head`. A known signature decides. Content without one
/// is `text/plain` when it reads as text, where a declared `text/*` subtype (`text/csv`) is
/// believed, and `application/octet-stream` otherwise: a client cannot make an executable a
/// PDF by naming it so.
pub(super) fn content_type(head: &[u8], declared: Option<&str>) -> String {
    if let Some(kind) = infer::get(head) {
        return kind.mime_type().to_owned();
    }
    if !looks_like_text(head) {
        return OCTET_STREAM.to_owned();
    }
    declared
        .map(|d| {
            d.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|d| d.starts_with("text/") && d.len() > "text/".len())
        .unwrap_or_else(|| PLAIN_TEXT.to_owned())
}

/// UTF-8 without NUL or other control characters than whitespace. The last few bytes may be
/// a character cut at the sniffing boundary.
fn looks_like_text(head: &[u8]) -> bool {
    let valid = match std::str::from_utf8(head) {
        Ok(text) => text,
        Err(e) if e.error_len().is_none() => {
            // A multi-byte character cut by the sniffing window.
            std::str::from_utf8(&head[..e.valid_up_to()]).unwrap_or("")
        }
        Err(_) => return false,
    };
    valid
        .chars()
        .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t' | '\x0c'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_decide_whatever_the_client_declares() {
        assert_eq!(content_type(b"%PDF-1.7\n", None), "application/pdf");
        let exe = b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00\xff\xff\x00\x00";
        let pe = content_type(exe, Some("application/pdf"));
        assert_eq!(pe, "application/vnd.microsoft.portable-executable");
        let mut elf = b"\x7fELF\x02\x01\x01\x00".to_vec();
        elf.resize(64, 0);
        assert_ne!(
            content_type(&elf, Some("application/pdf")),
            "application/pdf"
        );
        assert_eq!(
            content_type(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", None),
            "image/png"
        );
    }

    #[test]
    fn text_without_a_signature_is_plain_text_or_the_declared_text_type() {
        assert_eq!(content_type(b"a,b\n1,2\n", None), "text/plain");
        assert_eq!(
            content_type(b"a,b\n1,2\n", Some("text/csv; charset=utf-8")),
            "text/csv"
        );
        assert_eq!(
            content_type(b"a,b\n", Some("application/pdf")),
            "text/plain"
        );
        assert_eq!(
            content_type(b"\0\x01\x02binary", Some("text/plain")),
            OCTET_STREAM
        );
        assert_eq!(content_type(b"", None), "text/plain");
        // A character cut at the sniffing boundary is still text.
        assert_eq!(
            content_type("caf\u{e9}".as_bytes().split_last().unwrap().1, None),
            "text/plain"
        );
    }

    #[tokio::test]
    async fn the_sniffed_bytes_are_put_back() {
        let chunks: Vec<Result<Bytes, _>> = vec![
            Ok(Bytes::from_static(b"%PDF-1.7 ")),
            Ok(Bytes::from(vec![b'x'; SNIFF_BYTES])),
            Ok(Bytes::from_static(b"tail")),
        ];
        let body: ByteStream = Box::pin(futures::stream::iter(chunks));
        let (mime, rest) = sniff(body, None).await.unwrap();
        assert_eq!(mime, "application/pdf");
        let all: Vec<Bytes> = rest.map(|c| c.unwrap()).collect().await;
        assert_eq!(all.concat().len(), 9 + SNIFF_BYTES + 4);
    }
}
