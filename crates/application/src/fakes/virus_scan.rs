use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures::StreamExt;

use crate::error::AppError;
use crate::ports::blob_store::ByteStream;
use crate::ports::{ScanVerdict, VirusScanPort};

/// The EICAR anti-virus test string; every scanner flags a file containing it.
pub const EICAR: &str = r"X5O!P%@AP[4\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*";

/// A scanner that flags content containing [`EICAR`] (decision B10).
#[derive(Debug, Default)]
pub struct FakeVirusScan {
    unavailable: AtomicBool,
}

impl FakeVirusScan {
    /// While set, scans fail with `unavailable`, as when clamd is down.
    pub fn set_unavailable(&self, down: bool) {
        self.unavailable.store(down, Ordering::SeqCst);
    }
}

#[async_trait]
impl VirusScanPort for FakeVirusScan {
    async fn scan(&self, mut content: ByteStream) -> Result<ScanVerdict, AppError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AppError::unavailable("the virus scanner is unavailable"));
        }
        let mut all = Vec::new();
        while let Some(chunk) = content.next().await {
            all.extend_from_slice(&chunk.map_err(AppError::from)?);
        }
        let infected = all
            .windows(EICAR.len())
            .any(|window| window == EICAR.as_bytes());
        Ok(if infected {
            ScanVerdict::Infected("Eicar-Test-Signature".into())
        } else {
            ScanVerdict::Clean
        })
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::error::ErrorCode;

    fn stream(parts: &[&'static str]) -> ByteStream {
        let chunks: Vec<Result<Bytes, crate::BlobError>> = parts
            .iter()
            .map(|p| Ok(Bytes::from_static(p.as_bytes())))
            .collect();
        Box::pin(futures::stream::iter(chunks))
    }

    #[tokio::test]
    async fn eicar_is_flagged_even_across_chunks() {
        let scanner = FakeVirusScan::default();
        let (head, tail) = EICAR.split_at(20);
        let verdict = scanner
            .scan(stream(&["prefix ", head, tail]))
            .await
            .unwrap();
        assert!(matches!(verdict, ScanVerdict::Infected(_)));
        let verdict = scanner.scan(stream(&["%PDF-1.7 clean"])).await.unwrap();
        assert_eq!(verdict, ScanVerdict::Clean);
    }

    #[tokio::test]
    async fn a_down_scanner_is_unavailable() {
        let scanner = FakeVirusScan::default();
        scanner.set_unavailable(true);
        let err = scanner.scan(stream(&["x"])).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }
}
