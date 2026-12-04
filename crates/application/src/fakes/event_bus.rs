use async_trait::async_trait;
use rustdrive_domain::EventSeq;
use tokio::sync::broadcast;

use crate::error::AppError;
use crate::ports::{EventBus, Wake, Wakeups};

/// Wake-ups queued per subscriber before it lags and gets [`Wake::Resync`].
const CAPACITY: usize = 64;

/// An in-process event bus: every subscriber of this instance gets every published `seq`.
/// Two instances model two nodes that do not share a bus; share one `Arc` to model a cluster.
#[derive(Debug)]
pub struct FakeEventBus {
    sender: broadcast::Sender<EventSeq>,
}

impl Default for FakeEventBus {
    fn default() -> Self {
        Self {
            sender: broadcast::channel(CAPACITY).0,
        }
    }
}

#[async_trait]
impl EventBus for FakeEventBus {
    async fn publish(&self, seq: EventSeq) -> Result<(), AppError> {
        // No subscriber is not an error: nobody needed waking.
        let _ = self.sender.send(seq);
        Ok(())
    }

    async fn subscribe(&self) -> Result<Wakeups, AppError> {
        let receiver = self.sender.subscribe();
        Ok(Box::pin(futures::stream::unfold(
            receiver,
            |mut receiver| async move {
                let wake = match receiver.recv().await {
                    Ok(seq) => Wake::Committed(seq),
                    Err(broadcast::error::RecvError::Lagged(_)) => Wake::Resync,
                    Err(broadcast::error::RecvError::Closed) => return None,
                };
                Some((wake, receiver))
            },
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[tokio::test]
    async fn subscribers_are_woken_with_the_seq() {
        let bus = FakeEventBus::default();
        let mut a = bus.subscribe().await.unwrap();
        let mut b = bus.subscribe().await.unwrap();
        bus.publish(EventSeq(7)).await.unwrap();
        assert_eq!(a.next().await, Some(Wake::Committed(EventSeq(7))));
        assert_eq!(b.next().await, Some(Wake::Committed(EventSeq(7))));
    }

    #[tokio::test]
    async fn a_lagging_subscriber_is_told_to_resync() {
        let bus = FakeEventBus::default();
        let mut slow = bus.subscribe().await.unwrap();
        for seq in 0..=i64::try_from(CAPACITY).unwrap() {
            bus.publish(EventSeq(seq)).await.unwrap();
        }
        assert_eq!(slow.next().await, Some(Wake::Resync));
    }
}
