//! The development scanner: EICAR only, streamed.

use async_trait::async_trait;
use futures::StreamExt;
use rustdrive_application::AppError;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::{ScanVerdict, VirusScanPort};

/// The EICAR anti-virus test string.
pub const EICAR: &[u8] = br"X5O!P%@AP[4\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*";

/// The signature name [`EicarScanner`] reports.
pub const EICAR_SIGNATURE: &str = "Eicar-Test-Signature";

/// Flags content that contains [`EICAR`] anywhere, and releases everything else. It keeps at
/// most one chunk plus the string's length in memory. Development and tests only: it detects
/// no real malware.
#[derive(Debug, Clone, Copy, Default)]
pub struct EicarScanner;

#[async_trait]
impl VirusScanPort for EicarScanner {
    async fn scan(&self, mut content: ByteStream) -> Result<ScanVerdict, AppError> {
        // The tail of what was read so far, short enough never to hold the whole string.
        let mut window: Vec<u8> = Vec::with_capacity(EICAR.len() * 2);
        while let Some(chunk) = content.next().await {
            window.extend_from_slice(&chunk?);
            if window.windows(EICAR.len()).any(|w| w == EICAR) {
                return Ok(ScanVerdict::Infected(EICAR_SIGNATURE.into()));
            }
            let keep = window.len().min(EICAR.len() - 1);
            window.drain(..window.len() - keep);
        }
        Ok(ScanVerdict::Clean)
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use rustdrive_application::BlobError;

    use super::*;

    fn stream(parts: Vec<Vec<u8>>) -> ByteStream {
        let chunks: Vec<Result<Bytes, BlobError>> =
            parts.into_iter().map(|p| Ok(Bytes::from(p))).collect();
        Box::pin(futures::stream::iter(chunks))
    }

    async fn verdict(parts: Vec<Vec<u8>>) -> ScanVerdict {
        EicarScanner.scan(stream(parts)).await.unwrap()
    }

    #[tokio::test]
    async fn eicar_is_found_whole_or_split_over_many_chunks() {
        assert_eq!(
            verdict(vec![EICAR.to_vec()]).await,
            ScanVerdict::Infected(EICAR_SIGNATURE.into())
        );
        let mut parts = vec![b"prefix".to_vec()];
        parts.extend(EICAR.iter().map(|b| vec![*b]));
        parts.push(b"suffix".to_vec());
        assert!(matches!(verdict(parts).await, ScanVerdict::Infected(_)));
    }

    #[tokio::test]
    async fn other_content_is_clean() {
        let almost = EICAR[..EICAR.len() - 1].to_vec();
        assert_eq!(
            verdict(vec![almost, vec![0; 1 << 20], Vec::new()]).await,
            ScanVerdict::Clean
        );
        assert_eq!(verdict(Vec::new()).await, ScanVerdict::Clean);
    }

    #[tokio::test]
    async fn a_failing_stream_fails_the_scan() {
        let chunks: Vec<Result<Bytes, BlobError>> = vec![
            Ok(Bytes::from_static(b"x")),
            Err(BlobError::Transport("reset".into())),
        ];
        let err = EicarScanner
            .scan(Box::pin(futures::stream::iter(chunks)))
            .await
            .unwrap_err();
        assert_eq!(err.code(), rustdrive_application::ErrorCode::Unavailable);
    }
}
