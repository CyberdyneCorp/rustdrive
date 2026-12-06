//! `send_stream` (phase 6, decision C9): one request with a streamed body, for uploads too large
//! to buffer (Arweave data items and bundles, hundreds of MiB).
//!
//! Every rule of `send` holds: the URL, scheme and allowlist checks before DNS, one resolution
//! with every address checked, the connection pinned to the checked addresses, no redirects,
//! no proxy from the environment. Only the limits differ: the caller gives the total time and
//! the answer's size cap ([`EgressLimits`]) instead of `egress.timeout_seconds` and
//! `egress.max_response_bytes`. The body is pulled as the connection takes it, so memory stays
//! constant whatever its length; a declared `content_length` is sent and enforced (a body that
//! is shorter or longer fails the request instead of sending something else).

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::{Bytes, BytesMut};
use futures::Stream;
use reqwest::header::{CONTENT_LENGTH, HeaderValue};
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::{
    EgressError, EgressLimits, EgressResponse, EgressStreamRequest,
};

use crate::client::{EgressGuard, classify, method, request_headers, response_headers};

/// Checks and sends `request` within `request.limits.timeout`.
pub(crate) async fn send(
    guard: &EgressGuard,
    request: EgressStreamRequest,
) -> Result<EgressResponse, EgressError> {
    let limits = request.limits;
    tokio::time::timeout(limits.timeout, exchange(guard, request))
        .await
        .unwrap_or(Err(EgressError::Timeout))
}

async fn exchange(
    guard: &EgressGuard,
    request: EgressStreamRequest,
) -> Result<EgressResponse, EgressError> {
    let checked = guard
        .check(&request.url, &request.allowlist)
        .await
        .map_err(EgressError::Blocked)?;
    let mut headers = request_headers(&request.headers)?;
    if let Some(len) = request.content_length {
        headers.insert(CONTENT_LENGTH, HeaderValue::from(len));
    }
    let client = guard.pinned_client(&checked)?;
    let body = Exact::new(request.body, request.content_length);
    let response = client
        .request(method(request.method), checked.target.url)
        .headers(headers)
        .body(reqwest::Body::wrap_stream(body))
        .send()
        .await
        .map_err(|e| classify(&e))?;
    let status = response.status().as_u16();
    let headers = response_headers(response.headers());
    let body = read_capped(response, request.limits).await?;
    Ok(EgressResponse {
        status,
        headers,
        body,
    })
}

/// Reads at most `limits.max_response_bytes` of the answer.
async fn read_capped(
    mut response: reqwest::Response,
    limits: EgressLimits,
) -> Result<Bytes, EgressError> {
    let cap = limits.max_response_bytes;
    if response.content_length().is_some_and(|len| len > cap) {
        return Err(EgressError::TooLarge);
    }
    let mut body = BytesMut::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| classify(&e))? {
        if (body.len() + chunk.len()) as u64 > cap {
            return Err(EgressError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// The caller's body, failing as soon as it yields more than the declared length or ends
/// short of it, so the request is cut off rather than sent with other bytes than declared.
struct Exact {
    inner: ByteStream,
    expected: Option<u64>,
    seen: u64,
    done: bool,
}

impl Exact {
    fn new(inner: ByteStream, expected: Option<u64>) -> Self {
        Self {
            inner,
            expected,
            seen: 0,
            done: false,
        }
    }

    fn fail(&mut self, what: &str) -> Poll<Option<io::Result<Bytes>>> {
        self.done = true;
        Poll::Ready(Some(Err(io::Error::new(io::ErrorKind::InvalidData, what))))
    }
}

impl Stream for Exact {
    type Item = io::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        match this.inner.as_mut().poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(chunk))) => {
                this.seen += chunk.len() as u64;
                if this.expected.is_some_and(|len| this.seen > len) {
                    return this.fail("the body is longer than its declared length");
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(_))) => this.fail("the body could not be read"),
            Poll::Ready(None) if this.expected.is_some_and(|len| this.seen < len) => {
                this.fail("the body is shorter than its declared length")
            }
            Poll::Ready(None) => {
                this.done = true;
                Poll::Ready(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::{StreamExt, TryStreamExt, stream};
    use rustdrive_application::ports::blob_store::BlobError;

    use super::*;

    fn body(parts: &[&'static [u8]]) -> ByteStream {
        let parts: Vec<Result<Bytes, BlobError>> =
            parts.iter().map(|p| Ok(Bytes::from_static(p))).collect();
        stream::iter(parts).boxed()
    }

    async fn collect(exact: Exact) -> io::Result<Vec<u8>> {
        let parts: Vec<Bytes> = exact.try_collect().await?;
        Ok(parts.concat())
    }

    #[tokio::test]
    async fn a_body_of_the_declared_length_passes_through() {
        let exact = Exact::new(body(&[b"ab", b"cd"]), Some(4));
        assert_eq!(collect(exact).await.unwrap(), b"abcd");
        let unknown = Exact::new(body(&[b"ab"]), None);
        assert_eq!(collect(unknown).await.unwrap(), b"ab");
    }

    #[tokio::test]
    async fn a_longer_or_shorter_body_fails() {
        let longer = Exact::new(body(&[b"ab", b"cd"]), Some(3));
        assert!(collect(longer).await.is_err());
        let shorter = Exact::new(body(&[b"ab"]), Some(3));
        assert!(collect(shorter).await.is_err());
        let failing: ByteStream = stream::iter([Err(BlobError::NotFound)]).boxed();
        assert!(collect(Exact::new(failing, None)).await.is_err());
    }
}
