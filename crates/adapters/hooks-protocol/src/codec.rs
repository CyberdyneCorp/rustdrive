//! Length-delimited JSON frames.

use std::io;
use std::marker::PhantomData;

use bytes::BytesMut;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Decoder, Encoder, Framed, LengthDelimitedCodec};

use crate::messages::{CallerMessage, WorkerMessage};

/// The largest frame: 1 MiB of payload plus room for the JSON around base64.
pub const MAX_FRAME: usize = 1024 * 1024 + 64 * 1024;

/// A frame that could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    /// The connection failed, or a frame is longer than [`MAX_FRAME`].
    #[error("hook protocol I/O: {0}")]
    Io(#[from] io::Error),
    /// A frame is not a valid message.
    #[error("hook protocol message: {0}")]
    Json(#[from] serde_json::Error),
}

/// Encodes `E` and decodes `D` as JSON in length-delimited frames.
#[derive(Debug)]
pub struct JsonCodec<E, D> {
    frames: LengthDelimitedCodec,
    _types: PhantomData<fn(E) -> D>,
}

impl<E, D> Default for JsonCodec<E, D> {
    fn default() -> Self {
        Self {
            frames: LengthDelimitedCodec::builder()
                .max_frame_length(MAX_FRAME)
                .new_codec(),
            _types: PhantomData,
        }
    }
}

impl<E: Serialize, D> Encoder<E> for JsonCodec<E, D> {
    type Error = CodecError;

    fn encode(&mut self, item: E, dst: &mut BytesMut) -> Result<(), CodecError> {
        let json = serde_json::to_vec(&item)?;
        self.frames.encode(bytes::Bytes::from(json), dst)?;
        Ok(())
    }
}

impl<E, D: DeserializeOwned> Decoder for JsonCodec<E, D> {
    type Item = D;
    type Error = CodecError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<D>, CodecError> {
        match self.frames.decode(src)? {
            Some(frame) => Ok(Some(serde_json::from_slice(&frame)?)),
            None => Ok(None),
        }
    }
}

/// The caller's side: sends [`CallerMessage`], receives [`WorkerMessage`].
pub type CallerCodec = JsonCodec<CallerMessage, WorkerMessage>;
/// The hooks role's side: sends [`WorkerMessage`], receives [`CallerMessage`].
pub type WorkerCodec = JsonCodec<WorkerMessage, CallerMessage>;

/// A caller's framed connection.
pub type CallerFramed<T> = Framed<T, CallerCodec>;
/// A framed connection the hooks role accepted.
pub type WorkerFramed<T> = Framed<T, WorkerCodec>;

/// Frames a caller's connection.
pub fn caller<T: AsyncRead + AsyncWrite>(io: T) -> CallerFramed<T> {
    Framed::new(io, CallerCodec::default())
}

/// Frames a connection the hooks role accepted.
pub fn worker<T: AsyncRead + AsyncWrite>(io: T) -> WorkerFramed<T> {
    Framed::new(io, WorkerCodec::default())
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use futures::{SinkExt, StreamExt};

    use super::*;
    use crate::MAX_CHUNK_BYTES;

    #[tokio::test]
    async fn messages_cross_a_connection_both_ways() {
        let (a, b) = tokio::io::duplex(4 * MAX_FRAME);
        let (mut caller, mut worker) = (caller(a), worker(b));
        let hello = CallerMessage::Hello {
            version: crate::PROTOCOL_VERSION,
            token: "secret".into(),
        };
        caller.send(hello.clone()).await.unwrap();
        assert_eq!(worker.next().await.unwrap().unwrap(), hello);
        let refused = WorkerMessage::Refused {
            reason: "bad token".into(),
        };
        worker.send(refused.clone()).await.unwrap();
        assert_eq!(caller.next().await.unwrap().unwrap(), refused);
    }

    #[tokio::test]
    async fn the_largest_chunk_fits_in_a_frame() {
        let (a, b) = tokio::io::duplex(4 * MAX_FRAME);
        let (mut caller, mut worker) = (caller(a), worker(b));
        let data = Bytes::from(vec![0xFF; MAX_CHUNK_BYTES]);
        let part = CallerMessage::ComponentPart { data };
        caller.send(part.clone()).await.unwrap();
        assert_eq!(worker.next().await.unwrap().unwrap(), part);
    }

    #[test]
    fn a_frame_longer_than_the_limit_is_refused() {
        let mut codec = WorkerCodec::default();
        let mut src = BytesMut::new();
        let len = u32::try_from(MAX_FRAME + 1).unwrap();
        src.extend_from_slice(&len.to_be_bytes());
        src.extend_from_slice(&[b' '; 16]);
        assert!(matches!(codec.decode(&mut src), Err(CodecError::Io(_))));
    }

    #[test]
    fn a_frame_that_is_not_a_message_is_refused() {
        let mut codec = WorkerCodec::default();
        let mut src = BytesMut::new();
        src.extend_from_slice(&5u32.to_be_bytes());
        src.extend_from_slice(b"{\"a\":");
        assert!(matches!(codec.decode(&mut src), Err(CodecError::Json(_))));
    }
}
