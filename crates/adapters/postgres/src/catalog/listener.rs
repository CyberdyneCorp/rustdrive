//! Placement change notifications (decision T6): `NOTIFY rustdrive_placements, '<tenant>'`,
//! sent by the trigger on `tenant_placements` for every insert, update and delete.
//!
//! Each subscription holds one listener connection. When it drops, the listener reconnects
//! with a backoff and then sends [`PlacementChange::Resync`], because notifications sent while
//! it was away are lost. A subscriber that falls more than [`CAPACITY`] changes behind gets a
//! resync too. The connection closes once the subscriber is gone.

use std::time::Duration;

use futures::future::{Either, select};
use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_directory::{PlacementChange, PlacementChanges};
use rustdrive_domain::TenantId;
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::broadcast;

use crate::error::db_err;

/// The notification channel.
pub const CHANNEL: &str = "rustdrive_placements";
/// Changes queued for the subscriber before it is told to resync.
const CAPACITY: usize = 256;
const MIN_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Listening has started when this returns.
pub(super) async fn subscribe(pool: &PgPool) -> Result<PlacementChanges, AppError> {
    let listener = listen(pool).await.map_err(db_err)?;
    let (sender, receiver) = broadcast::channel(CAPACITY);
    tokio::spawn(pump(pool.clone(), listener, sender));
    Ok(changes(receiver))
}

async fn listen(pool: &PgPool) -> Result<PgListener, sqlx::Error> {
    let mut listener = PgListener::connect_with(pool).await?;
    listener.listen(CHANNEL).await?;
    Ok(listener)
}

/// Why forwarding stopped.
enum Stopped {
    ConnectionLost,
    SubscriberGone,
}

/// Forwards notifications, reconnecting after a loss, until the subscriber is gone.
async fn pump(pool: PgPool, mut listener: PgListener, sender: broadcast::Sender<PlacementChange>) {
    while let Stopped::ConnectionLost = forward(&mut listener, &sender).await {
        let Some(again) = reconnect(&pool, &sender).await else {
            return;
        };
        listener = again;
        tracing::info!("catalog placement listener reconnected; routing caches resync");
        if sender.send(PlacementChange::Resync).is_err() {
            return;
        }
    }
}

async fn forward(
    listener: &mut PgListener,
    sender: &broadcast::Sender<PlacementChange>,
) -> Stopped {
    loop {
        // `try_recv` answers `None` (or an error) when the connection is lost instead of
        // reconnecting silently, so the loss is never hidden from the subscriber.
        let received = match select(Box::pin(listener.try_recv()), Box::pin(sender.closed())).await
        {
            Either::Left((received, _)) => received,
            Either::Right(_) => return Stopped::SubscriberGone,
        };
        let notification = match received {
            Ok(Some(notification)) => notification,
            Ok(None) => return Stopped::ConnectionLost,
            Err(err) => {
                tracing::warn!(error = %err, "catalog placement listener lost its connection");
                return Stopped::ConnectionLost;
            }
        };
        let change = notification
            .payload()
            .parse::<TenantId>()
            .map_or(PlacementChange::Resync, PlacementChange::Tenant);
        if sender.send(change).is_err() {
            return Stopped::SubscriberGone;
        }
    }
}

/// A new listener, or `None` once the subscriber is gone.
async fn reconnect(
    pool: &PgPool,
    sender: &broadcast::Sender<PlacementChange>,
) -> Option<PgListener> {
    let mut backoff = MIN_BACKOFF;
    while sender.receiver_count() > 0 {
        tokio::time::sleep(backoff).await;
        match listen(pool).await {
            Ok(listener) => return Some(listener),
            Err(err) => {
                tracing::warn!(error = %err, "catalog placement listener cannot reconnect yet");
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
    None
}

fn changes(receiver: broadcast::Receiver<PlacementChange>) -> PlacementChanges {
    Box::pin(futures::stream::unfold(
        receiver,
        |mut receiver| async move {
            let change = match receiver.recv().await {
                Ok(change) => change,
                Err(broadcast::error::RecvError::Lagged(_)) => PlacementChange::Resync,
                Err(broadcast::error::RecvError::Closed) => return None,
            };
            Some((change, receiver))
        },
    ))
}
