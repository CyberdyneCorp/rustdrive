//! The connection to one caller, as the run sees it: a run's store owns it while the component
//! runs, so host calls can ask the caller, and gives it back for `Done`.

use futures::future::BoxFuture;
use futures::{SinkExt, StreamExt};
use rustdrive_hooks_protocol::{CallerMessage, CodecError, WorkerFramed, WorkerMessage};
use tokio::io::{AsyncRead, AsyncWrite};

/// Sends [`WorkerMessage`]s and receives [`CallerMessage`]s.
pub trait Link: Send {
    /// Sends one message.
    fn send(&mut self, message: WorkerMessage) -> BoxFuture<'_, Result<(), CodecError>>;
    /// The next message; `None` once the caller closed the connection.
    fn recv(&mut self) -> BoxFuture<'_, Result<Option<CallerMessage>, CodecError>>;
}

/// A link over any boxed connection.
pub type BoxLink = Box<dyn Link>;

impl<T> Link for WorkerFramed<T>
where
    T: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn send(&mut self, message: WorkerMessage) -> BoxFuture<'_, Result<(), CodecError>> {
        Box::pin(SinkExt::send(self, message))
    }

    fn recv(&mut self) -> BoxFuture<'_, Result<Option<CallerMessage>, CodecError>> {
        Box::pin(async move { self.next().await.transpose() })
    }
}
