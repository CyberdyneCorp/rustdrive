//! The clamd `INSTREAM` client.
//!
//! Protocol (clamd(8)): send `zINSTREAM\0`, then frames of a 4-byte big-endian length and that
//! many bytes, then a zero length. clamd answers one NUL-terminated line: `stream: OK`,
//! `stream: <signature> FOUND`, or `<reason> ERROR`. When the content exceeds its
//! `StreamMaxLength`, clamd answers `INSTREAM size limit exceeded. ERROR` and closes the
//! connection, so a write may fail before the reply is read.

use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::{ScanVerdict, VirusScanPort};
use rustdrive_application::{AppError, BlobError, ErrorCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Largest frame sent to clamd. Content chunks are split to this size, never joined.
pub const FRAME_BYTES: usize = 64 * 1024;

/// Longest reply read from clamd.
const MAX_REPLY: usize = 4096;

/// How to reach clamd and what it accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClamdSettings {
    /// `host:port` of clamd's TCP socket.
    pub addr: String,
    /// Deadline for one whole scan: connect, stream and verdict.
    pub timeout: Duration,
    /// Largest content scanned. Keep it at or below clamd's `StreamMaxLength`.
    pub max_stream_bytes: u64,
}

/// Scans through clamd (decision B10).
#[derive(Debug, Clone)]
pub struct ClamdScanner {
    settings: ClamdSettings,
}

impl ClamdScanner {
    pub fn new(settings: ClamdSettings) -> Self {
        Self { settings }
    }
}

/// Why a scan produced no verdict.
#[derive(Debug)]
enum ScanError {
    /// clamd is unreachable, failed, or broke the protocol: worth retrying.
    Unavailable(String),
    /// The content is larger than the scanner accepts: retrying cannot help.
    TooLarge,
    /// Reading the content failed.
    Content(BlobError),
}

impl From<ScanError> for AppError {
    fn from(err: ScanError) -> Self {
        match err {
            ScanError::Unavailable(reason) => {
                AppError::unavailable(format!("the virus scanner is unavailable: {reason}"))
            }
            ScanError::TooLarge => AppError::new(
                ErrorCode::PayloadTooLarge,
                "the content is larger than the virus scanner accepts",
            ),
            ScanError::Content(err) => err.into(),
        }
    }
}

fn io_err(err: &std::io::Error) -> ScanError {
    ScanError::Unavailable(err.to_string())
}

#[async_trait]
impl VirusScanPort for ClamdScanner {
    async fn scan(&self, content: ByteStream) -> Result<ScanVerdict, AppError> {
        match tokio::time::timeout(self.settings.timeout, self.exchange(content)).await {
            Ok(result) => result.map_err(AppError::from),
            Err(_) => Err(ScanError::Unavailable("the scan timed out".into()).into()),
        }
    }
}

impl ClamdScanner {
    async fn exchange(&self, content: ByteStream) -> Result<ScanVerdict, ScanError> {
        let mut conn = TcpStream::connect(&self.settings.addr)
            .await
            .map_err(|e| io_err(&e))?;
        match self.send(&mut conn, content).await {
            Ok(()) => verdict(&read_reply(&mut conn).await?),
            // clamd may have refused the stream and closed the connection: its reply says why.
            Err(ScanError::Unavailable(reason)) => match read_reply(&mut conn).await {
                Ok(reply) if !reply.is_empty() => verdict(&reply),
                _ => Err(ScanError::Unavailable(reason)),
            },
            Err(other) => Err(other),
        }
    }

    /// Sends the command, the content in frames of at most [`FRAME_BYTES`], and the end mark.
    async fn send(&self, conn: &mut TcpStream, mut content: ByteStream) -> Result<(), ScanError> {
        conn.write_all(b"zINSTREAM\0")
            .await
            .map_err(|e| io_err(&e))?;
        let mut sent: u64 = 0;
        while let Some(chunk) = content.next().await {
            let chunk = chunk.map_err(ScanError::Content)?;
            sent += chunk.len() as u64;
            if sent > self.settings.max_stream_bytes {
                return Err(ScanError::TooLarge);
            }
            for frame in chunk.chunks(FRAME_BYTES) {
                write_frame(conn, frame).await?;
            }
        }
        write_frame(conn, &[]).await
    }
}

async fn write_frame(conn: &mut TcpStream, frame: &[u8]) -> Result<(), ScanError> {
    // A frame is at most FRAME_BYTES long, so its length fits.
    let len = u32::try_from(frame.len()).unwrap_or(u32::MAX);
    conn.write_all(&len.to_be_bytes())
        .await
        .map_err(|e| io_err(&e))?;
    conn.write_all(frame).await.map_err(|e| io_err(&e))
}

/// Reads clamd's reply up to its NUL terminator or the end of the connection.
async fn read_reply(conn: &mut TcpStream) -> Result<String, ScanError> {
    let mut reply = Vec::new();
    let mut buf = [0_u8; 512];
    while reply.len() < MAX_REPLY && !reply.contains(&0) {
        let n = conn.read(&mut buf).await.map_err(|e| io_err(&e))?;
        if n == 0 {
            break;
        }
        reply.extend_from_slice(&buf[..n]);
    }
    let end = reply.iter().position(|b| *b == 0).unwrap_or(reply.len());
    Ok(String::from_utf8_lossy(&reply[..end]).trim().to_owned())
}

/// The verdict a reply carries.
fn verdict(reply: &str) -> Result<ScanVerdict, ScanError> {
    if reply.contains("size limit exceeded") {
        return Err(ScanError::TooLarge);
    }
    let body = reply.strip_prefix("stream:").map_or(reply, str::trim);
    if body == "OK" {
        return Ok(ScanVerdict::Clean);
    }
    match body.strip_suffix(" FOUND") {
        Some(signature) if !signature.is_empty() => Ok(ScanVerdict::Infected(signature.into())),
        _ => Err(ScanError::Unavailable(format!("clamd answered `{reply}`"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_map_to_verdicts() {
        assert_eq!(verdict("stream: OK").unwrap(), ScanVerdict::Clean);
        assert_eq!(
            verdict("stream: Eicar-Test-Signature FOUND").unwrap(),
            ScanVerdict::Infected("Eicar-Test-Signature".into())
        );
        assert!(matches!(
            verdict("INSTREAM size limit exceeded. ERROR"),
            Err(ScanError::TooLarge)
        ));
        for odd in ["", "stream:  FOUND", "lstat() failed. ERROR", "PONG"] {
            assert!(
                matches!(verdict(odd), Err(ScanError::Unavailable(_))),
                "{odd}"
            );
        }
    }

    #[test]
    fn errors_map_to_retryable_and_final_codes() {
        let code = |e| AppError::from(e).code();
        assert_eq!(
            code(ScanError::Unavailable("down".into())),
            ErrorCode::Unavailable
        );
        assert_eq!(code(ScanError::TooLarge), ErrorCode::PayloadTooLarge);
        assert_eq!(
            code(ScanError::Content(BlobError::Transport("reset".into()))),
            ErrorCode::Unavailable
        );
    }
}
