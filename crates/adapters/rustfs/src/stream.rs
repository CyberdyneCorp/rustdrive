//! Conversions between the port's `ByteStream` and the SDK's streaming body, without buffering.

use aws_sdk_s3::primitives::ByteStream as S3Body;
use bytes::Bytes;
use futures::{TryStreamExt, stream};
use http_body::Frame;
use http_body_util::StreamBody;
use rustdrive_application::{BlobError, ByteStream};
use sync_wrapper::SyncStream;

/// Wraps a port stream as an SDK request body. Chunks flow through one at a time.
///
/// The SDK needs a `Sync` body; `SyncStream` provides it without requiring every producer of a
/// `ByteStream` to be `Sync`.
pub(crate) fn to_s3_body(body: ByteStream) -> S3Body {
    let frames = SyncStream::new(body)
        .map_ok(Frame::data)
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>);
    S3Body::from_body_1_x(StreamBody::new(frames))
}

/// Wraps an SDK response body as a port stream.
pub(crate) fn from_s3_body(body: S3Body) -> ByteStream {
    let chunks = stream::unfold(body, |mut body| async move {
        let item = body.next().await?;
        let item: Result<Bytes, BlobError> = item.map_err(|e| BlobError::Transport(e.to_string()));
        Some((item, body))
    });
    Box::pin(chunks)
}
