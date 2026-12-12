//! The activity feed (decision D-4c.5, task B.7): the live stream of `GET /v1/changes/watch`,
//! resumed with `Last-Event-ID` from the TUI's own cursor file, `cursor-<tenant>-tui` (decision
//! D-4c.7 C10), so `rustdrive changes --follow` and the TUI never move each other's cursor.
//! When the stream cannot open or fails (a 429, a node that does not serve it, a dropped
//! connection), the feed polls `GET /v1/changes` through 4b's [`Follower`] from the same file,
//! tries the stream again after [`STREAM_RETRY`], and says so once.

use std::path::Path;
use std::time::{Duration, Instant};

use rustdrive_client::Client;
use rustdrive_client::follow::{CursorFile, FollowError, Follower};
use rustdrive_client::types::changes::Change;
use tokio::sync::Mutex;

use super::watch::{Message, Stopped, Watch};
use crate::remote::{ActivityBatch, FeedEvent, RemoteError, RemoteResult, UploadReceived};

/// The cursor-file label that keeps the TUI's cursor apart from the CLI's.
pub const CURSOR_LABEL: &str = "tui";

/// The event kind of a file-request notification.
pub const UPLOAD_RECEIVED: &str = "file_request.upload_received";

/// How long the feed polls before it tries the stream again.
pub const STREAM_RETRY: Duration = Duration::from_mins(1);

/// One session's activity feed. It starts on first use: from the cursor file, or at the current
/// end of the feed when the file holds none.
#[derive(Debug)]
pub struct Feed {
    client: Client,
    cursor_file: CursorFile,
    follower: Mutex<Option<Follower>>,
    stream: Mutex<Stream>,
    stream_retry: Duration,
}

#[derive(Debug, Default)]
struct Stream {
    watch: Option<Watch>,
    /// Polling until then.
    retry_at: Option<Instant>,
    /// The cursor after the change the stream handed out, saved by [`Feed::commit`].
    pending: Option<String>,
    /// The fallback has been reported.
    warned: bool,
}

impl Feed {
    pub fn new(client: Client, cursor_file: CursorFile) -> Self {
        Self {
            client,
            cursor_file,
            follower: Mutex::new(None),
            stream: Mutex::new(Stream::default()),
            stream_retry: STREAM_RETRY,
        }
    }

    /// Tries the stream again after `retry` of polling instead of [`STREAM_RETRY`].
    #[cfg(test)]
    #[must_use]
    pub fn with_stream_retry(mut self, retry: Duration) -> Self {
        self.stream_retry = retry;
        self
    }

    /// The feed of `tenant` (from `GET /v1/me`) with the cursor in `dir`, else in the default
    /// state directory; `None` when no home directory is known.
    pub fn for_tenant(client: Client, tenant: &str, dir: Option<&Path>) -> Option<Self> {
        let file = match dir {
            Some(dir) => CursorFile::in_dir(dir, tenant, Some(CURSOR_LABEL)),
            None => CursorFile::default_for(tenant, Some(CURSOR_LABEL))?,
        };
        Some(Self::new(client, file))
    }

    /// [`crate::remote::Remote::next_activity`]: from the stream while it works, else polled.
    /// An expired cursor restarts the feed at its end and reports the gap as
    /// [`ActivityBatch::missed`].
    pub async fn next(&self) -> RemoteResult<ActivityBatch> {
        let mut stream = self.stream.lock().await;
        let mut warning = None;
        if stream.retry_at.is_none_or(|at| Instant::now() >= at) {
            stream.retry_at = None;
            match self.streamed(&mut stream).await {
                Ok(batch) => return Ok(batch),
                Err(Fallback(reason)) => warning = self.fall_back(&mut stream, &reason),
            }
        }
        drop(stream);
        let mut batch = self.polled().await?;
        batch.warning = warning;
        Ok(batch)
    }

    /// [`crate::remote::Remote::commit_activity`].
    pub async fn commit(&self) -> RemoteResult<()> {
        if let Some(cursor) = self.stream.lock().await.pending.take() {
            self.cursor_file.save(&cursor).map_err(|e| local(&e))?;
        }
        match self.follower.lock().await.as_mut() {
            Some(follower) => follower.commit().map_err(error_of),
            None => Ok(()),
        }
    }

    /// Polls until the retry, and reports the first fallback.
    fn fall_back(&self, stream: &mut Stream, reason: &str) -> Option<String> {
        stream.watch = None;
        stream.pending = None;
        stream.retry_at = Some(Instant::now() + self.stream_retry);
        (!std::mem::replace(&mut stream.warned, true)).then(|| {
            format!(
                "Live updates are unavailable ({reason}); checking for changes every few seconds."
            )
        })
    }

    /// The next change from the stream, opened from the committed cursor.
    async fn streamed(&self, stream: &mut Stream) -> Result<ActivityBatch, Fallback> {
        let mut received = false;
        loop {
            let watch = match &mut stream.watch {
                Some(watch) => watch,
                slot => match self.open().await? {
                    Opened::Watch(watch) => slot.insert(watch),
                    Opened::Expired => return Ok(missed()),
                },
            };
            match watch.next().await {
                Ok(Message { id, change }) => {
                    received = true;
                    if let Some(change) = change {
                        stream.pending = Some(id);
                        return Ok(ActivityBatch {
                            events: vec![event_of(change)],
                            ..ActivityBatch::default()
                        });
                    }
                    // Past changes the caller may not see: nothing to hand out.
                    match &mut stream.pending {
                        Some(pending) => *pending = id,
                        None => self.cursor_file.save(&id).map_err(Fallback::of)?,
                    }
                }
                // A stream the server ends is reopened, unless it ended before saying anything.
                Err(Stopped::Ended) if received => stream.watch = None,
                Err(Stopped::Ended) => return Err(Fallback("the stream closed".into())),
                Err(Stopped::Failed(reason)) => return Err(Fallback(reason)),
            }
        }
    }

    async fn open(&self) -> Result<Opened, Fallback> {
        // The poller's cursor is stale once the stream moves the file.
        *self.follower.lock().await = None;
        let cursor = self.committed().await.map_err(Fallback::of)?;
        match Watch::open(&self.client, &cursor).await {
            Ok(watch) => Ok(Opened::Watch(watch)),
            Err(error) if error.status() == Some(410) => {
                let start = self.client.start_cursor().await.map_err(Fallback::of)?;
                self.cursor_file.save(&start.cursor).map_err(Fallback::of)?;
                Ok(Opened::Expired)
            }
            Err(error) => Err(Fallback::of(error)),
        }
    }

    /// The committed cursor; the current end of the feed (saved at once) when there is none.
    async fn committed(&self) -> RemoteResult<String> {
        if let Some(cursor) = self.cursor_file.load().map_err(|e| local(&e))? {
            return Ok(cursor);
        }
        let start = self.client.start_cursor().await?.cursor;
        self.cursor_file.save(&start).map_err(|e| local(&e))?;
        Ok(start)
    }

    async fn polled(&self) -> RemoteResult<ActivityBatch> {
        let mut guard = self.follower.lock().await;
        let follower = match &mut *guard {
            Some(follower) => follower,
            slot => slot.insert(self.start().await?),
        };
        match follower.next_batch().await {
            Ok(changes) => Ok(ActivityBatch {
                events: changes.into_iter().map(event_of).collect(),
                ..ActivityBatch::default()
            }),
            Err(FollowError::CursorExpired) => {
                follower.resync().await.map_err(error_of)?;
                Ok(missed())
            }
            Err(error) => Err(error_of(error)),
        }
    }

    async fn start(&self) -> RemoteResult<Follower> {
        Follower::start(self.client.clone(), self.cursor_file.clone(), None)
            .await
            .map_err(error_of)
    }
}

enum Opened {
    Watch(Watch),
    /// The cursor had expired; the feed restarts at its end.
    Expired,
}

/// Why the stream gave up, in a few words for the one-time warning.
struct Fallback(String);

impl Fallback {
    fn of(error: impl std::fmt::Display) -> Self {
        Self(error.to_string())
    }
}

fn missed() -> ActivityBatch {
    ActivityBatch {
        missed: true,
        ..ActivityBatch::default()
    }
}

fn local(error: &std::io::Error) -> RemoteError {
    RemoteError::Local {
        message: format!("the activity cursor file: {error}"),
    }
}

fn error_of(error: FollowError) -> RemoteError {
    match error {
        FollowError::Api(error) => error.into(),
        // The cursor file failed, or (outside `next`, which resyncs) the cursor expired.
        FollowError::Cursor(_) | FollowError::CursorExpired => RemoteError::Protocol {
            message: error.to_string(),
        },
    }
}

/// The feed row of a change. The name is the node's (the new one for a rename); a
/// file-request upload carries who sent what.
pub fn event_of(change: Change) -> FeedEvent {
    let text = |key: &str| change.fields.get(key).and_then(|v| v.as_str());
    let name = text("name")
        .or_else(|| change.fields.get("name")?.get("new")?.as_str())
        .map(str::to_owned);
    let upload = (change.kind == UPLOAD_RECEIVED).then(|| UploadReceived {
        uploader: text("uploader_name").unwrap_or_default().to_owned(),
        verified: change
            .fields
            .get("uploader_verified")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        size: change
            .fields
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
    });
    FeedEvent {
        kind: change.kind,
        at: change.at,
        actor: change.actor,
        file_id: change.file_id,
        name,
        upload,
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
    use serde_json::json;
    use time::OffsetDateTime;
    use uuid::Uuid;

    use super::*;
    use crate::remote::http::test_server::{MEMBER, client, serve};

    fn change(kind: &str, fields: &serde_json::Value) -> Change {
        Change {
            kind: kind.into(),
            file_id: Some(Uuid::from_u128(7)),
            drive_id: None,
            actor: None,
            at: OffsetDateTime::UNIX_EPOCH,
            fields: fields.as_object().cloned().unwrap_or_default(),
        }
    }

    #[test]
    fn an_upload_to_a_file_request_is_a_notification() {
        let event = event_of(change(
            UPLOAD_RECEIVED,
            &json!({"request": "r", "node": "n", "name": "report.pdf", "size": 2048,
                   "uploader_name": "Dana", "uploader_verified": false}),
        ));
        assert_eq!(event.name.as_deref(), Some("report.pdf"));
        assert_eq!(
            event.upload,
            Some(UploadReceived {
                uploader: "Dana".into(),
                verified: false,
                size: 2048,
            })
        );
    }

    #[test]
    fn a_rename_shows_the_new_name_and_other_events_are_not_notifications() {
        let event = event_of(change(
            "file.renamed",
            &json!({"name": {"old": "a.txt", "new": "b.txt"}}),
        ));
        assert_eq!(event.name.as_deref(), Some("b.txt"));
        assert_eq!(event.upload, None);
        assert_eq!(event_of(change("file.trashed", &json!({}))).name, None);
    }

    async fn create(client: &Client, parent_id: Uuid, name: &str) {
        let request = CreateFileRequest {
            name: name.into(),
            parent_id,
            kind: CreateKind::Folder,
            shortcut_target_id: None,
            description: None,
        };
        client.create_file(&request, None).await.unwrap();
    }

    fn names(batch: &ActivityBatch) -> Vec<&str> {
        batch
            .events
            .iter()
            .filter_map(|e| e.name.as_deref())
            .collect()
    }

    #[tokio::test]
    async fn a_new_session_resumes_after_the_last_committed_batch() {
        let (world, base) = serve().await;
        let (_, root) = world.personal_drive("alice").await;
        let alice = client(&base, MEMBER);
        let dir = tempfile::tempdir().unwrap();
        let file = CursorFile::new(dir.path().join("cursor-t-tui"));

        // A first session saves the current end of the feed as its start.
        drop(
            Feed::new(alice.clone(), file.clone())
                .start()
                .await
                .unwrap(),
        );
        let first = Feed::new(alice.clone(), file.clone());
        create(&alice, root.id.as_uuid(), "one").await;
        let batch = first.next().await.unwrap();
        assert_eq!(names(&batch), ["one"]);
        first.commit().await.unwrap();

        create(&alice, root.id.as_uuid(), "two").await;
        let uncommitted = first.next().await.unwrap();
        assert_eq!(names(&uncommitted), ["two"]);
        drop(first);

        // A restart hands out the uncommitted batch again: nothing is lost.
        let second = Feed::new(alice, file);
        assert_eq!(names(&second.next().await.unwrap()), ["two"]);
    }

    /// A canned `/v1/changes` server: the stream answers `watch` (a status and a body), the
    /// polled feed one change after any cursor, and `start-cursor` "s9". It records each
    /// stream request's `Last-Event-ID`.
    async fn canned(
        watch: u16,
        body: &'static str,
    ) -> (Client, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::Router;
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::get;

        let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = opened.clone();
        let app = Router::new()
            .route(
                "/v1/changes/watch",
                get(move |headers: HeaderMap| {
                    let seen = seen.clone();
                    async move {
                        let id = headers.get("last-event-id").and_then(|v| v.to_str().ok());
                        seen.lock().unwrap().push(id.unwrap_or_default().to_owned());
                        let status = StatusCode::from_u16(watch).unwrap();
                        let kind = if status.is_success() {
                            "text/event-stream"
                        } else {
                            "application/problem+json"
                        };
                        (status, [("content-type", kind)], body)
                    }
                }),
            )
            .route(
                "/v1/changes",
                get(|| async {
                    axum::Json(json!({"changes": [{"kind": "file.created", "fileId": null, "driveId": null, "actor": null,
                        "at": "2026-01-01T00:00:00Z", "fields": {"name": "polled.txt"}}],
                        "nextCursor": "p1", "upToDate": false}))
                }),
            )
            .route(
                "/v1/changes/start-cursor",
                get(|| async { axum::Json(json!({"cursor": "s9"})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (client(&base, MEMBER), opened)
    }

    fn feed_at(client: Client, cursor: &str) -> (Feed, CursorFile, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let file = CursorFile::new(dir.path().join("cursor-t-tui"));
        file.save(cursor).unwrap();
        (Feed::new(client, file.clone()), file, dir)
    }

    const STREAM: &str = "retry: 2000\n\n: keepalive\n\nid: c1\n\nid: c2\ndata: {\"kind\":\"file.created\",\"fileId\":null,\"driveId\":null,\"actor\":null,\"at\":\"2026-01-01T00:00:00Z\",\"fields\":{\"name\":\"streamed.txt\"}}\n\n";

    #[tokio::test]
    async fn the_stream_resumes_from_the_committed_cursor_and_commit_saves_its_id() {
        let (client, opened) = canned(200, STREAM).await;
        let (feed, file, _dir) = feed_at(client, "c0");
        let batch = feed.next().await.unwrap();
        assert_eq!(names(&batch), ["streamed.txt"]);
        assert_eq!(batch.warning, None);
        assert_eq!(
            *opened.lock().unwrap(),
            ["c0"],
            "Last-Event-ID is the committed cursor"
        );
        assert_eq!(
            file.load().unwrap().as_deref(),
            Some("c1"),
            "a message without data moves the cursor at once"
        );
        feed.commit().await.unwrap();
        assert_eq!(file.load().unwrap().as_deref(), Some("c2"));
    }

    #[tokio::test]
    async fn a_refused_stream_falls_back_to_polling_says_so_once_and_retries_later() {
        let (client, opened) = canned(429, "{\"title\":\"too many streams\"}").await;
        let (feed, _file, _dir) = feed_at(client.clone(), "c0");
        let first = feed.next().await.unwrap();
        assert_eq!(names(&first), ["polled.txt"], "polled instead");
        assert!(first.warning.is_some(), "{first:?}");
        feed.commit().await.unwrap();
        let second = feed.next().await.unwrap();
        assert_eq!(second.warning, None);
        assert_eq!(
            opened.lock().unwrap().len(),
            1,
            "no new stream within a minute"
        );

        let (feed, _file, _dir) = feed_at(client, "c0");
        let feed = feed.with_stream_retry(Duration::ZERO);
        assert!(feed.next().await.unwrap().warning.is_some());
        let again = feed.next().await.unwrap();
        assert_eq!(opened.lock().unwrap().len(), 3, "the stream is tried again");
        assert_eq!(again.warning, None, "the warning is said once");
    }

    #[tokio::test]
    async fn an_expired_cursor_restarts_the_stream_at_the_end_of_the_feed() {
        let (client, _) = canned(410, "{\"title\":\"expired\"}").await;
        let (feed, file, _dir) = feed_at(client, "old");
        let batch = feed.next().await.unwrap();
        assert!(batch.missed && batch.events.is_empty(), "{batch:?}");
        assert_eq!(file.load().unwrap().as_deref(), Some("s9"));
    }

    #[tokio::test]
    async fn a_server_without_the_stream_is_polled() {
        // The in-process router has no watch hub: 503.
        let (world, base) = serve().await;
        let (_, root) = world.personal_drive("alice").await;
        let alice = client(&base, MEMBER);
        let dir = tempfile::tempdir().unwrap();
        let feed = Feed::new(alice.clone(), CursorFile::new(dir.path().join("c")));
        drop(feed.start().await.unwrap());
        create(&alice, root.id.as_uuid(), "one").await;
        let batch = feed.next().await.unwrap();
        assert_eq!(names(&batch), ["one"]);
        assert!(batch.warning.is_some());
    }
}
