//! Reading a text file for the model gateway (change `ai-metadata-pipeline`, AI6): the content
//! is checked as UTF-8 and cut at a limit. There is no parser, and neither the name nor the
//! declared type is asked.

use std::fmt;

use futures::StreamExt;

use super::PlainStream;
use crate::error::AppError;

const BYTE_ORDER_MARK: char = '\u{FEFF}';

/// The beginning of a text file.
#[derive(Clone, PartialEq, Eq)]
pub struct TextExcerpt {
    pub text: String,
    /// The file goes on after `text`: a result is based on the beginning only.
    pub truncated: bool,
}

/// The size only: the text is the file's.
impl fmt::Debug for TextExcerpt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextExcerpt")
            .field("bytes", &self.text.len())
            .field("truncated", &self.truncated)
            .finish()
    }
}

/// How reading a file as text ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextReading {
    Text(TextExcerpt),
    /// Nothing but white space, or nothing at all.
    Empty,
    /// Not UTF-8, or with a NUL character, which text does not hold.
    NotText,
}

/// Reads at most `max_bytes` of `content` as text, cut before a character that does not fit.
/// Reading stops there: what follows is neither fetched nor checked. An `Err` is not the
/// file's fault.
pub async fn read_text(
    mut content: PlainStream,
    max_bytes: usize,
) -> Result<TextReading, AppError> {
    let mut bytes: Vec<u8> = Vec::new();
    while bytes.len() <= max_bytes {
        let Some(chunk) = content.next().await else {
            break;
        };
        bytes.extend_from_slice(&chunk?);
    }
    Ok(excerpt(&bytes, max_bytes))
}

/// The text at the start of `bytes`, which go past `max_bytes` when the file does.
fn excerpt(bytes: &[u8], max_bytes: usize) -> TextReading {
    let truncated = bytes.len() > max_bytes;
    let kept = &bytes[..bytes.len().min(max_bytes)];
    let Some(text) = whole_characters(kept, truncated) else {
        return TextReading::NotText;
    };
    if text.contains('\0') {
        return TextReading::NotText;
    }
    let text = text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text);
    if text.trim().is_empty() {
        return TextReading::Empty;
    }
    TextReading::Text(TextExcerpt {
        text: text.to_owned(),
        truncated,
    })
}

/// `bytes` as UTF-8. An incomplete last character is left out when `cut`, and is damage
/// otherwise.
fn whole_characters(bytes: &[u8], cut: bool) -> Option<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(err) if cut && err.error_len().is_none() => {
            std::str::from_utf8(&bytes[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use futures::stream;

    use super::*;

    /// `content` in chunks of 3 bytes, so characters are split between them.
    fn chunks(content: &[u8]) -> PlainStream {
        let chunks: Vec<Result<Bytes, AppError>> = content
            .chunks(3)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();
        Box::pin(stream::iter(chunks))
    }

    async fn read(content: &[u8], max: usize) -> TextReading {
        read_text(chunks(content), max).await.unwrap()
    }

    fn text(text: &str, truncated: bool) -> TextReading {
        TextReading::Text(TextExcerpt {
            text: text.to_owned(),
            truncated,
        })
    }

    #[tokio::test]
    async fn text_is_read_whole_within_the_limit() {
        let content = "Olá, reunião às 10h ☕\n";
        assert_eq!(read(content.as_bytes(), 200).await, text(content, false));
        let exact = content.len();
        assert_eq!(read(content.as_bytes(), exact).await, text(content, false));
        let marked = format!("\u{FEFF}{content}");
        assert_eq!(read(marked.as_bytes(), 200).await, text(content, false));
    }

    #[tokio::test]
    async fn a_cut_never_splits_a_character() {
        // 1, 2, 3 and 4 bytes: boundaries at 1, 3, 6 and 10.
        let content = "aã☕👩z";
        let cases = [
            (1, "a"),
            (2, "a"),
            (3, "aã"),
            (4, "aã"),
            (5, "aã"),
            (6, "aã☕"),
            (7, "aã☕"),
            (8, "aã☕"),
            (9, "aã☕"),
            (10, "aã☕👩"),
        ];
        for (max, expected) in cases {
            assert_eq!(
                read(content.as_bytes(), max).await,
                text(expected, true),
                "cut at {max}"
            );
        }
    }

    #[tokio::test]
    async fn binary_data_is_not_text() {
        let cases: [(&[u8], &str); 6] = [
            (b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", "a PNG named .txt"),
            (
                b"PK\x03\x04\x14\0\0\0",
                "a ZIP, valid UTF-8 but for its NULs",
            ),
            (b"\xFF\xFEO\0l\0", "UTF-16"),
            (b"Ol\xE1, reuni\xE3o", "Latin-1"),
            (b"abc\xE2\x98", "a last character that never ends"),
            (b"\xC0\xAF", "an overlong form"),
        ];
        for (content, what) in cases {
            assert_eq!(read(content, 200).await, TextReading::NotText, "{what}");
        }
        assert_eq!(
            read(b"ab\xFFcdef", 5).await,
            TextReading::NotText,
            "damage before the cut"
        );
    }

    #[tokio::test]
    async fn an_empty_file_has_nothing_to_read() {
        for content in ["", " \r\n\t ", "\u{FEFF}", "\u{FEFF}\n"] {
            assert_eq!(
                read(content.as_bytes(), 200).await,
                TextReading::Empty,
                "{content:?}"
            );
        }
    }

    #[tokio::test]
    async fn reading_stops_at_the_limit() {
        let endless = stream::iter(0..).map(|n| {
            assert!(n < 10, "read on past the limit");
            Ok(Bytes::from_static(b"0123456789"))
        });
        let reading = read_text(Box::pin(endless), 25).await.unwrap();
        assert_eq!(reading, text("0123456789012345678901234", true));
    }

    #[tokio::test]
    async fn a_failing_stream_is_an_error_not_a_verdict() {
        let failing = stream::iter([
            Ok(Bytes::from_static(b"abc")),
            Err(AppError::unavailable("storage")),
        ]);
        assert!(read_text(Box::pin(failing), 200).await.is_err());
    }

    #[test]
    fn debug_output_shows_no_text() {
        let shown = format!("{:?}", text("secret words", false));
        assert!(!shown.contains("secret"), "{shown}");
    }
}
