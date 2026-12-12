//! `GET /v1/changes/watch` (task B.7): the change feed as Server-Sent Events. Each message's
//! `id` is a feed cursor, so the stream resumes with `Last-Event-ID` from the cursor the TUI last
//! committed; a message with an `id` and no `data` only moves that cursor.

use rustdrive_client::types::changes::{Change, WatchChangesQuery};
use rustdrive_client::{ByteStream, Client, Error};

/// One SSE message of the stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// The cursor after this message.
    pub id: String,
    /// The change, when the caller may see it.
    pub change: Option<Change>,
}

/// Why the stream stopped handing out messages.
#[derive(Debug)]
pub enum Stopped {
    /// The server closed the stream; reconnect at once.
    Ended,
    /// The connection or a message failed; fall back to polling.
    Failed(String),
}

/// An open stream.
pub struct Watch {
    body: ByteStream,
    /// Raw bytes not yet split into messages; decoded only per complete message, so a
    /// character split across two chunks survives.
    buffer: Vec<u8>,
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch").finish_non_exhaustive()
    }
}

impl Watch {
    /// Opens the stream after `cursor`.
    pub async fn open(client: &Client, cursor: &str) -> Result<Self, Error> {
        let body = client
            .watch_changes(&WatchChangesQuery::default(), Some(cursor))
            .await?;
        Ok(Self {
            body,
            buffer: Vec::new(),
        })
    }

    /// The next message with an `id`; comments, `retry` lines and messages without one are
    /// skipped.
    pub async fn next(&mut self) -> Result<Message, Stopped> {
        loop {
            while let Some(block) = take_block(&mut self.buffer) {
                if let Some(message) = parse(&block).map_err(Stopped::Failed)? {
                    return Ok(message);
                }
            }
            match self.body.chunk().await {
                Ok(Some(bytes)) => self.buffer.extend_from_slice(&bytes),
                Ok(None) => return Err(Stopped::Ended),
                Err(error) => return Err(Stopped::Failed(error.to_string())),
            }
        }
    }
}

/// Removes the first complete message (up to a blank line) from `buffer` and decodes it.
fn take_block(buffer: &mut Vec<u8>) -> Option<String> {
    normalize_newlines(buffer);
    let end = buffer.windows(2).position(|pair| pair == b"\n\n")?;
    let block = String::from_utf8_lossy(&buffer[..end]).into_owned();
    buffer.drain(..end + 2);
    Some(block)
}

/// Turns every `\r\n` into `\n`, byte by byte (both are ASCII, so no character is split). A
/// trailing `\r` stays until the next chunk says whether a `\n` follows it.
fn normalize_newlines(buffer: &mut Vec<u8>) {
    let mut normalized = Vec::with_capacity(buffer.len());
    for (index, &byte) in buffer.iter().enumerate() {
        if byte != b'\r' || buffer.get(index + 1) != Some(&b'\n') {
            normalized.push(byte);
        }
    }
    *buffer = normalized;
}

/// The message of one SSE block; `None` for a block without an `id`.
fn parse(block: &str) -> Result<Option<Message>, String> {
    let mut id = None;
    let mut data = Vec::new();
    for line in block.lines() {
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "id" => id = Some(value.to_owned()),
            "data" => data.push(value),
            // Comments (an empty field), `retry` and `event` carry nothing the TUI needs.
            _ => {}
        }
    }
    let Some(id) = id else {
        return Ok(None);
    };
    let change = if data.is_empty() {
        None
    } else {
        let json = data.join("\n");
        Some(serde_json::from_str(&json).map_err(|e| format!("a malformed change: {e}"))?)
    };
    Ok(Some(Message { id, change }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_split_on_blank_lines_and_comments_are_skipped() {
        let mut buffer = b"retry: 2000\n\n: keepalive\n\nid: c1\r\n\r\nid: c2\ndat".to_vec();
        let blocks: Vec<_> = std::iter::from_fn(|| take_block(&mut buffer)).collect();
        assert_eq!(blocks, ["retry: 2000", ": keepalive", "id: c1"]);
        assert_eq!(
            buffer, b"id: c2\ndat",
            "an incomplete message waits for more bytes"
        );
        assert_eq!(parse(&blocks[0]).unwrap(), None);
        assert_eq!(parse(&blocks[1]).unwrap(), None);
        assert_eq!(
            parse(&blocks[2]).unwrap(),
            Some(Message {
                id: "c1".into(),
                change: None
            })
        );
    }

    #[test]
    fn a_message_with_data_carries_its_change() {
        let block = "id: c9\ndata: {\"kind\":\"file.created\",\"fileId\":null,\"driveId\":null,\ndata: \"actor\":null,\"at\":\"2026-01-01T00:00:00Z\",\"fields\":{\"name\":\"a\"}}";
        let message = parse(block).unwrap().unwrap();
        assert_eq!(message.id, "c9");
        assert_eq!(message.change.unwrap().kind, "file.created");
        assert!(parse("id: c\ndata: {").is_err());
    }

    #[test]
    fn a_character_split_across_chunks_survives() {
        let message = "id: c3\ndata: {\"kind\":\"file.created\",\"fileId\":null,\"driveId\":null,\"actor\":null,\"at\":\"2026-01-01T00:00:00Z\",\"fields\":{\"name\":\"café.txt\"}}\n\n";
        let bytes = message.as_bytes();
        let split = message.find('é').unwrap() + 1; // inside the two-byte `é`
        let mut buffer = bytes[..split].to_vec();
        assert_eq!(take_block(&mut buffer), None, "half a message waits");
        buffer.extend_from_slice(&bytes[split..]);
        let block = take_block(&mut buffer).unwrap();
        let change = parse(&block).unwrap().unwrap().change.unwrap();
        assert_eq!(change.fields["name"], "café.txt");
        assert_eq!(buffer, b"");
    }

    #[test]
    fn a_crlf_split_across_chunks_still_ends_a_message() {
        let mut buffer = b"id: c4\r\n\r".to_vec();
        assert_eq!(take_block(&mut buffer), None);
        buffer.extend_from_slice(b"\nid: c5");
        assert_eq!(take_block(&mut buffer).as_deref(), Some("id: c4"));
        assert_eq!(buffer, b"id: c5");
    }
}
