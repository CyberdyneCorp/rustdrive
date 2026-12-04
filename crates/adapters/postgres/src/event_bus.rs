//! `EventBus` over Postgres `LISTEN/NOTIFY` (decision B4).
//!
//! A wake-up is a `NOTIFY` on [`CHANNEL`] whose payload is the committed `seq` in decimal and
//! nothing else. One listener connection per process feeds every local subscriber through a
//! broadcast channel. When that connection drops, the listener reconnects with a backoff and,
//! once it is listening again, sends [`Wake::Resync`]: notifications sent while it was away are
//! lost, so subscribers re-read from their last seen `seq`. A subscriber that falls more than
//! [`CAPACITY`] wake-ups behind gets [`Wake::Resync`] too.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{EventBus, Wake, Wakeups};
use rustdrive_domain::EventSeq;
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{Mutex, broadcast};
use tokio::task::JoinHandle;

use crate::Database;
use crate::error::db_err;

/// The notification channel.
pub const CHANNEL: &str = "rustdrive_events";
/// Wake-ups queued per subscriber before it is told to resync.
const CAPACITY: usize = 256;
const MIN_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// The process-wide bus. Cheap to share behind an `Arc`; the listener connection opens on the
/// first [`EventBus::subscribe`] and closes when the bus is dropped.
#[derive(Debug)]
pub struct PgEventBus {
    pool: PgPool,
    listener: Mutex<Option<Fanout>>,
}

/// The running listener task and the sender it feeds.
#[derive(Debug)]
struct Fanout {
    sender: broadcast::Sender<Wake>,
    task: JoinHandle<()>,
}

impl Drop for PgEventBus {
    fn drop(&mut self) {
        if let Some(fanout) = self.listener.get_mut() {
            fanout.task.abort();
        }
    }
}

impl PgEventBus {
    pub fn new(db: &Database) -> Self {
        Self {
            pool: db.pool().clone(),
            listener: Mutex::new(None),
        }
    }

    async fn listen(pool: &PgPool) -> Result<PgListener, sqlx::Error> {
        let mut listener = PgListener::connect_with(pool).await?;
        listener.listen(CHANNEL).await?;
        Ok(listener)
    }
}

/// Forwards notifications until the connection drops, then reconnects and asks for a resync.
async fn pump(pool: PgPool, mut listener: PgListener, sender: broadcast::Sender<Wake>) {
    loop {
        forward(&mut listener, &sender).await;
        listener = reconnect(&pool).await;
        tracing::info!("event bus listener reconnected; subscribers resync");
        let _ = sender.send(Wake::Resync);
    }
}

/// Returns when the connection is lost.
async fn forward(listener: &mut PgListener, sender: &broadcast::Sender<Wake>) {
    loop {
        // `try_recv` answers `None` (or an error) when the connection is lost instead of
        // reconnecting silently, so the loss is never hidden from subscribers.
        let notification = match listener.try_recv().await {
            Ok(Some(n)) => n,
            Ok(None) => return,
            Err(err) => {
                tracing::warn!(error = %err, "event bus listener lost its connection");
                return;
            }
        };
        let wake = match notification.payload().parse::<i64>() {
            Ok(seq) => Wake::Committed(EventSeq(seq)),
            Err(_) => Wake::Resync,
        };
        // No subscriber is not an error.
        let _ = sender.send(wake);
    }
}

async fn reconnect(pool: &PgPool) -> PgListener {
    let mut backoff = MIN_BACKOFF;
    loop {
        tokio::time::sleep(backoff).await;
        match PgEventBus::listen(pool).await {
            Ok(listener) => return listener,
            Err(err) => {
                tracing::warn!(error = %err, "event bus listener cannot reconnect yet");
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

fn wakeups(receiver: broadcast::Receiver<Wake>) -> Wakeups {
    Box::pin(futures::stream::unfold(
        receiver,
        |mut receiver| async move {
            let wake = match receiver.recv().await {
                Ok(wake) => wake,
                Err(broadcast::error::RecvError::Lagged(_)) => Wake::Resync,
                Err(broadcast::error::RecvError::Closed) => return None,
            };
            Some((wake, receiver))
        },
    ))
}

#[async_trait]
impl EventBus for PgEventBus {
    async fn publish(&self, seq: EventSeq) -> Result<(), AppError> {
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(CHANNEL)
            .bind(seq.0.to_string())
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(())
    }

    /// Listening has started when this returns, so a `seq` committed afterwards wakes the
    /// subscriber.
    async fn subscribe(&self) -> Result<Wakeups, AppError> {
        let mut slot = self.listener.lock().await;
        if let Some(fanout) = slot.as_ref() {
            return Ok(wakeups(fanout.sender.subscribe()));
        }
        let listener = Self::listen(&self.pool).await.map_err(db_err)?;
        let (sender, receiver) = broadcast::channel(CAPACITY);
        let task = tokio::spawn(pump(self.pool.clone(), listener, sender.clone()));
        *slot = Some(Fanout { sender, task });
        Ok(wakeups(receiver))
    }
}
