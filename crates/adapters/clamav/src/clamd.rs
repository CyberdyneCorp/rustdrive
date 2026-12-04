//! The clamd `INSTREAM` client.
//!
//! Protocol (clamd(8)): send `zINSTREAM\0`, then frames of a 4-byte big-endian length and that
//! many bytes, then a zero length. clamd answers one NUL-terminated line: `stream: OK`,
//! `stream: <signature> FOUND`, or `<reason> ERROR`. When the content exceeds its
//! `StreamMaxLength`, clamd answers `INSTREAM size limit exceeded. ERROR` and closes the
//! connection, so a write may fail before the reply is read.
//!
//! Fail closed: only a complete stream can come back clean. With `AlertExceedsMax`, clamd
//! reports a scan it cut short (`MaxScanTime`, `MaxRecursion`, `MaxFiles`, ...) as
//! `stream: Heuristics.Limits.Exceeded.<limit> FOUND`; that is unscannable content, not a
//! verdict, so it maps to `payload_too_large` and the file stays quarantined.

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
    /// Deadline for each step of a scan: connecting, reading and sending each chunk of
    /// content, and the verdict after the last byte. The verdict waits for clamd's scan, so
    /// keep it above clamd's `MaxScanTime`; a large file then never needs a longer deadline.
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
    /// The content is larger than the scanner accepts, or exceeded one of clamd's scan limits:
    /// retrying cannot help.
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
                "the content exceeds the virus scanner's limits",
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
        self.exchange(content).await.map_err(AppError::from)
    }
}

impl ClamdScanner {
    async fn exchange(&self, content: ByteStream) -> Result<ScanVerdict, ScanError> {
        let connect = TcpStream::connect(&self.settings.addr);
        let mut conn = self.step(connect).await?.map_err(|e| io_err(&e))?;
        match self.send(&mut conn, content).await {
            Ok(()) => verdict(&self.step(read_reply(&mut conn)).await??),
            // clamd may have refused the stream and closed the connection: its reply says why.
            Err(ScanError::Unavailable(reason)) => {
                let reply = self.step(read_reply(&mut conn)).await.and_then(|r| r);
                refusal(reply, reason)
            }
            Err(other) => Err(other),
        }
    }

    /// Runs one step of the exchange under the per-step deadline.
    async fn step<T>(&self, fut: impl Future<Output = T>) -> Result<T, ScanError> {
        tokio::time::timeout(self.settings.timeout, fut)
            .await
            .map_err(|_| ScanError::Unavailable("the scan timed out".into()))
    }

    /// Sends the command, the content in frames of at most [`FRAME_BYTES`], and the end mark.
    async fn send(&self, conn: &mut TcpStream, mut content: ByteStream) -> Result<(), ScanError> {
        self.step(conn.write_all(b"zINSTREAM\0"))
            .await?
            .map_err(|e| io_err(&e))?;
        let mut sent: u64 = 0;
        while let Some(chunk) = self.step(content.next()).await? {
            let chunk = chunk.map_err(ScanError::Content)?;
            sent += chunk.len() as u64;
            if sent > self.settings.max_stream_bytes {
                return Err(ScanError::TooLarge);
            }
            for frame in chunk.chunks(FRAME_BYTES) {
                self.step(write_frame(conn, frame)).await??;
            }
        }
        self.step(write_frame(conn, &[])).await?
    }
}

/// What a reply read after an incomplete send means. clamd never saw the end mark, so the
/// content was not scanned whole: only a refusal (size limit) or a detection in the part it
/// read is a verdict; anything else, `stream: OK` included, keeps the send's failure.
fn refusal(reply: Result<String, ScanError>, reason: String) -> Result<ScanVerdict, ScanError> {
    match reply.map(|r| verdict(&r)) {
        Ok(Err(ScanError::TooLarge)) => Err(ScanError::TooLarge),
        Ok(Ok(ScanVerdict::Infected(signature))) => Ok(ScanVerdict::Infected(signature)),
        _ => Err(ScanError::Unavailable(reason)),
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

/// clamd's signature prefix for a scan it stopped at one of its limits (`AlertExceedsMax`).
const LIMITS_EXCEEDED: &str = "Heuristics.Limits.Exceeded.";

/// The verdict a reply carries. `OK` and `FOUND` count only with the `stream:` prefix.
fn verdict(reply: &str) -> Result<ScanVerdict, ScanError> {
    if reply.contains("size limit exceeded") {
        return Err(ScanError::TooLarge);
    }
    let unexpected = || ScanError::Unavailable(format!("clamd answered `{reply}`"));
    let body = reply.strip_prefix("stream:").ok_or_else(unexpected)?.trim();
    if body == "OK" {
        return Ok(ScanVerdict::Clean);
    }
    match body.strip_suffix(" FOUND") {
        Some(signature) if signature.starts_with(LIMITS_EXCEEDED) => Err(ScanError::TooLarge),
        Some(signature) if !signature.is_empty() => Ok(ScanVerdict::Infected(signature.into())),
        _ => Err(unexpected()),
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
        for unscannable in [
            "INSTREAM size limit exceeded. ERROR",
            "stream: Heuristics.Limits.Exceeded.MaxScanTime FOUND",
            "stream: Heuristics.Limits.Exceeded.MaxRecursion FOUND",
        ] {
            assert!(
                matches!(verdict(unscannable), Err(ScanError::TooLarge)),
                "{unscannable}"
            );
        }
        for odd in [
            "",
            "OK",
            "Eicar-Test-Signature FOUND",
            "stream:  FOUND",
            "lstat() failed. ERROR",
            "PONG",
        ] {
            assert!(
                matches!(verdict(odd), Err(ScanError::Unavailable(_))),
                "{odd}"
            );
        }
    }

    #[test]
    fn only_a_refusal_or_a_detection_counts_after_an_incomplete_send() {
        let after = |reply: &str| refusal(Ok(reply.to_owned()), "reset".into());
        assert!(matches!(after("stream: OK"), Err(ScanError::Unavailable(r)) if r == "reset"));
        assert!(matches!(after(""), Err(ScanError::Unavailable(_))));
        assert!(matches!(
            after("INSTREAM size limit exceeded. ERROR"),
            Err(ScanError::TooLarge)
        ));
        assert_eq!(
            after("stream: Eicar-Test-Signature FOUND").unwrap(),
            ScanVerdict::Infected("Eicar-Test-Signature".into())
        );
        let unread = refusal(Err(ScanError::Unavailable("eof".into())), "reset".into());
        assert!(matches!(unread, Err(ScanError::Unavailable(r)) if r == "reset"));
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
