//! `GET /v1/changes/watch` (decisions C3, C4 of phase 5): the node's one event-bus
//! subscription fanned out to its server-sent-event streams, and the per-principal stream cap.
//!
//! - **One subscription per node.** [`WatchHub`] subscribes to the bus when the first stream
//!   opens and turns every wake-up into a bump of one `watch` channel that all streams follow.
//!   A wake-up only says "read again": a stream that misses some reads them on its next one.
//! - **Reads go through [`list_changes`]**, so a stream shows exactly what `GET /v1/changes`
//!   would, recomputing what the caller may read at every read: a revoked share or drive
//!   membership applies from the next read on. A stream reads at most once per [`COALESCE`]
//!   after a wake-up, every [`POLL`] without one, and at once again while a read stopped
//!   inside a backlog.
//! - **Keep-alives and lifetime.** A stream yields [`WatchItem::KeepAlive`] after
//!   [`WatchSettings::keepalive`] without a message, and ends after
//!   [`WatchSettings::max_duration`] or at [`WatchHub::shutdown`], also in the middle of a
//!   backlog or of a read's events; the client reconnects from its last cursor. A read that
//!   fails also ends the stream, after yielding the error.
//! - **Checkpoints.** Reads move past changes the caller may not see (other drives, unreadable
//!   nodes, kinds outside `kinds`). A stream yields [`WatchItem::Checkpoint`] for that position
//!   after every read while it catches up over a backlog, and instead of a keep-alive otherwise,
//!   so a reconnecting client never rescans a hidden range it already crossed.
//! - **Cap.** A `(tenant, subject)` holds at most [`WatchSettings::max_streams_per_principal`]
//!   streams on one node; one more is 429 with `Retry-After` ([`RETRY_AFTER`]).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use futures::StreamExt;
use futures_core::Stream;
use rustdrive_domain::{DriveId, Event, EventKind, EventSeq, SubjectId, TenantId};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{FeedPosition, ListChanges, MAX_PAGE_SIZE, list_changes, start_cursor};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::{EventBus, Wakeups};
use crate::usecases::Services;

/// Shortest gap between a wake-up and the read it causes, so a burst of commits costs one read.
pub const COALESCE: Duration = Duration::from_millis(250);
/// Longest gap between reads without a wake-up: a lost notification only delays delivery.
pub const POLL: Duration = Duration::from_secs(5);
/// `Retry-After` of a stream refused by the per-principal cap.
pub const RETRY_AFTER: Duration = Duration::from_secs(5);

/// The `changes.watch_*` settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchSettings {
    /// A `:` comment after this long without a message (`changes.watch_keepalive_seconds`).
    pub keepalive: Duration,
    /// Open streams per `(tenant, subject)` on one node
    /// (`changes.watch_max_streams_per_principal`).
    pub max_streams_per_principal: u32,
    /// A stream closes after this long; the client reconnects (`changes.watch_max_seconds`).
    pub max_duration: Duration,
}

impl Default for WatchSettings {
    fn default() -> Self {
        Self {
            keepalive: Duration::from_secs(20),
            max_streams_per_principal: 10,
            max_duration: Duration::from_mins(15),
        }
    }
}

/// What a stream follows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchRequest {
    /// Changes after this position; `None` starts at the current end of the feed.
    pub after: Option<EventSeq>,
    /// Only this drive; the caller must be able to read it (404 otherwise).
    pub drive: Option<DriveId>,
    /// Only these kinds; `None` for every kind.
    pub kinds: Option<BTreeSet<EventKind>>,
}

/// One message of a stream.
#[derive(Debug, Clone, PartialEq)]
pub enum WatchItem {
    /// A change the caller may read, in commit order. Its position is `(event.seq, event.at)`.
    Change(Event),
    /// Nothing to send for [`WatchSettings::keepalive`].
    KeepAlive,
    /// The stream read past changes the caller may not see, up to this position: resuming from
    /// it skips them. Never earlier than the last [`WatchItem::Change`].
    Checkpoint(FeedPosition),
}

/// An open stream. It ends at the stream's lifetime, at shutdown, or after a failed read's
/// error; dropping it closes it and frees its place under the cap.
pub type WatchStream = Pin<Box<dyn Stream<Item = Result<WatchItem, AppError>> + Send>>;

/// The node's watch streams: one per process, shared by every request.
#[derive(Debug, Clone)]
pub struct WatchHub {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    bus: Arc<dyn EventBus>,
    settings: WatchSettings,
    signal: watch::Sender<Signal>,
    streams: Mutex<HashMap<Principal, u32>>,
    /// Forwards the bus's wake-ups to `signal`; started by the first stream.
    pump: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(pump) = self.pump.get_mut() {
            pump.abort();
        }
    }
}

/// What every stream follows: a bump per wake-up, and shutdown.
#[derive(Debug, Clone, Copy, Default)]
struct Signal {
    wakes: u64,
    closed: bool,
}

type Principal = (TenantId, SubjectId);

impl WatchHub {
    pub fn new(bus: Arc<dyn EventBus>, settings: WatchSettings) -> Self {
        Self {
            inner: Arc::new(Inner {
                bus,
                settings,
                signal: watch::Sender::new(Signal::default()),
                streams: Mutex::default(),
                pump: tokio::sync::Mutex::new(None),
            }),
        }
    }

    /// The bus the hub subscribes to.
    pub fn bus(&self) -> &Arc<dyn EventBus> {
        &self.inner.bus
    }

    pub fn settings(&self) -> WatchSettings {
        self.inner.settings
    }

    /// Ends every stream at once and refuses new ones (503), so open streams never hold the
    /// shutdown drain.
    pub fn shutdown(&self) {
        self.inner.signal.send_modify(|signal| signal.closed = true);
    }

    /// Streams `ctx`'s principal holds open on this node.
    pub fn open_streams(&self, ctx: &RequestContext) -> u32 {
        let principal = (ctx.tenant, ctx.subject.clone());
        self.inner.streams().get(&principal).copied().unwrap_or(0)
    }

    /// Opens a stream for `ctx`. Everything that can refuse it happens here, before the
    /// stream starts: 503 after shutdown, 429 over the cap, 404 for an unreadable `drive`, and
    /// any failure of the first read.
    pub async fn open(
        &self,
        services: Arc<Services>,
        ctx: RequestContext,
        request: WatchRequest,
    ) -> Result<WatchStream, AppError> {
        if self.inner.signal.borrow().closed {
            return Err(AppError::unavailable("the node is shutting down"));
        }
        let permit = Permit::admit(&self.inner, &ctx)?;
        self.listen().await?;
        // Following the signal before the first read: a commit during it wakes the stream.
        let signal = self.inner.signal.subscribe();
        let after = match request.after {
            Some(after) => after,
            None => start_cursor(&services, &ctx).await?.seq,
        };
        let now = Instant::now();
        let mut state = StreamState {
            cmd: ListChanges {
                after,
                drive: request.drive,
                limit: MAX_PAGE_SIZE,
                kinds: request.kinds,
            },
            services,
            ctx,
            signal,
            pending: VecDeque::new(),
            checkpoint: None,
            behind: false,
            woken: false,
            failed: false,
            last_read: now,
            last_sent: now,
            deadline: now + self.inner.settings.max_duration,
            keepalive: self.inner.settings.keepalive,
            _permit: permit,
        };
        state.read().await?;
        Ok(Box::pin(futures::stream::unfold(
            state,
            |mut state| async move { state.next().await.map(|item| (item, state)) },
        )))
    }

    /// Subscribes to the bus unless the hub already follows it. A subscription that ended (the
    /// bus shut down) is replaced; meanwhile streams poll.
    async fn listen(&self) -> Result<(), AppError> {
        let mut pump = self.inner.pump.lock().await;
        if pump.as_ref().is_some_and(|task| !task.is_finished()) {
            return Ok(());
        }
        let wakeups = self.inner.bus.subscribe().await?;
        *pump = Some(tokio::spawn(forward(wakeups, Arc::downgrade(&self.inner))));
        Ok(())
    }
}

impl Inner {
    fn streams(&self) -> std::sync::MutexGuard<'_, HashMap<Principal, u32>> {
        self.streams.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Bumps the signal on every wake-up until the bus or the hub goes away.
async fn forward(mut wakeups: Wakeups, hub: Weak<Inner>) {
    while wakeups.next().await.is_some() {
        let Some(hub) = hub.upgrade() else {
            return;
        };
        hub.signal
            .send_modify(|signal| signal.wakes = signal.wakes.wrapping_add(1));
    }
}

/// A stream's place under the per-principal cap, given back when the stream is dropped.
#[derive(Debug)]
struct Permit {
    inner: Arc<Inner>,
    principal: Principal,
}

impl Permit {
    fn admit(inner: &Arc<Inner>, ctx: &RequestContext) -> Result<Self, AppError> {
        let principal = (ctx.tenant, ctx.subject.clone());
        let mut streams = inner.streams();
        let open = streams.get(&principal).copied().unwrap_or(0);
        if open >= inner.settings.max_streams_per_principal {
            return Err(AppError::rate_limited(RETRY_AFTER));
        }
        streams.insert(principal.clone(), open + 1);
        Ok(Self {
            inner: inner.clone(),
            principal,
        })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut streams = self.inner.streams();
        if let Some(open) = streams.get_mut(&self.principal) {
            *open = open.saturating_sub(1);
            if *open == 0 {
                streams.remove(&self.principal);
            }
        }
    }
}

/// What the stream does next.
enum Step {
    Read,
    Woken,
    KeepAlive,
    End,
}

#[derive(Debug)]
struct StreamState {
    services: Arc<Services>,
    ctx: RequestContext,
    /// The next read; `after` moves past every event read, shown or not.
    cmd: ListChanges,
    signal: watch::Receiver<Signal>,
    /// Read and not yet yielded.
    pending: VecDeque<Event>,
    /// Where the reads got past the last change yielded or to yield, when that is further.
    checkpoint: Option<FeedPosition>,
    /// The last read stopped inside a backlog: read again at once.
    behind: bool,
    /// A wake-up arrived since the last read.
    woken: bool,
    /// A read failed; its error was the last item.
    failed: bool,
    last_read: Instant,
    last_sent: Instant,
    deadline: Instant,
    keepalive: Duration,
    _permit: Permit,
}

impl StreamState {
    async fn next(&mut self) -> Option<Result<WatchItem, AppError>> {
        loop {
            if self.ended() {
                return None;
            }
            if let Some(item) = self.ready() {
                return Some(Ok(self.sent(item)));
            }
            match self.wait().await {
                Step::Read => {
                    if let Err(err) = self.read().await {
                        self.failed = true;
                        return Some(Err(err));
                    }
                }
                Step::Woken => self.woken = true,
                Step::KeepAlive => {
                    let item = self
                        .checkpoint
                        .take()
                        .map_or(WatchItem::KeepAlive, WatchItem::Checkpoint);
                    return Some(Ok(self.sent(item)));
                }
                Step::End => return None,
            }
        }
    }

    /// After a failed read, at shutdown or past the lifetime: checked before every item, so
    /// neither a backlog nor a read's pending events hold the stream open.
    fn ended(&self) -> bool {
        self.failed || self.signal.borrow().closed || Instant::now() >= self.deadline
    }

    /// What can go out without waiting: a pending change, or the checkpoint of a backlog read.
    fn ready(&mut self) -> Option<WatchItem> {
        if let Some(event) = self.pending.pop_front() {
            return Some(WatchItem::Change(event));
        }
        if self.behind {
            return self.checkpoint.take().map(WatchItem::Checkpoint);
        }
        None
    }

    fn sent(&mut self, item: WatchItem) -> WatchItem {
        self.last_sent = Instant::now();
        item
    }

    /// Waits for the next thing to do: a read (backlog, coalesced wake-up or poll), a
    /// wake-up, a keep-alive, or the end.
    async fn wait(&mut self) -> Step {
        let keepalive_at = self.last_sent + self.keepalive;
        if self.behind {
            return if Instant::now() >= keepalive_at {
                Step::KeepAlive
            } else {
                Step::Read
            };
        }
        let read_at = self.last_read + if self.woken { COALESCE } else { POLL };
        let timer = read_at.min(keepalive_at).min(self.deadline);
        if self.woken {
            tokio::time::sleep_until(timer).await;
        } else {
            match tokio::time::timeout_at(timer, self.signal.changed()).await {
                Ok(Ok(())) => return Step::Woken,
                Ok(Err(_)) => return Step::End,
                Err(_) => {}
            }
        }
        let now = Instant::now();
        if now >= self.deadline {
            Step::End
        } else if now >= read_at {
            Step::Read
        } else {
            Step::KeepAlive
        }
    }

    /// One `list_changes` from the current position.
    async fn read(&mut self) -> Result<(), AppError> {
        self.signal.mark_unchanged();
        self.woken = false;
        self.last_read = Instant::now();
        let page = list_changes(&self.services, &self.ctx, &self.cmd).await?;
        let shown_up_to = page.events.last().map_or(self.cmd.after, |event| event.seq);
        if page.next.seq > shown_up_to {
            self.checkpoint = Some(page.next);
        } else if !page.events.is_empty() {
            self.checkpoint = None;
        }
        self.cmd.after = page.next.seq;
        self.behind = !page.up_to_date;
        self.pending.extend(page.events);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
