//! The activity feed: `GET /v1/changes` through 4b's [`Follower`] (decision D-4c.5), from the
//! TUI's own cursor file, `cursor-<tenant>-tui` (decision D-4c.7 C10), so `rustdrive changes
//! --follow` and the TUI never move each other's cursor.

use std::path::Path;

use rustdrive_client::Client;
use rustdrive_client::follow::{CursorFile, FollowError, Follower};
use rustdrive_client::types::changes::Change;
use tokio::sync::Mutex;

use crate::remote::{ActivityBatch, FeedEvent, RemoteError, RemoteResult, UploadReceived};

/// The cursor-file label that keeps the TUI's cursor apart from the CLI's.
pub const CURSOR_LABEL: &str = "tui";

/// The event kind of a file-request notification.
pub const UPLOAD_RECEIVED: &str = "file_request.upload_received";

/// One session's activity feed. The follower starts on first use: from the cursor file, or at
/// the current end of the feed when the file holds none.
#[derive(Debug)]
pub struct Feed {
    client: Client,
    cursor_file: CursorFile,
    follower: Mutex<Option<Follower>>,
}

impl Feed {
    pub fn new(client: Client, cursor_file: CursorFile) -> Self {
        Self {
            client,
            cursor_file,
            follower: Mutex::new(None),
        }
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

    /// [`crate::remote::Remote::next_activity`]. An expired cursor restarts the feed at its end
    /// and reports the gap as [`ActivityBatch::missed`].
    pub async fn next(&self) -> RemoteResult<ActivityBatch> {
        let mut guard = self.follower.lock().await;
        let follower = match &mut *guard {
            Some(follower) => follower,
            slot => slot.insert(self.start().await?),
        };
        match follower.next_batch().await {
            Ok(changes) => Ok(ActivityBatch {
                events: changes.into_iter().map(event_of).collect(),
                missed: false,
            }),
            Err(FollowError::CursorExpired) => {
                follower.resync().await.map_err(error_of)?;
                Ok(ActivityBatch {
                    events: Vec::new(),
                    missed: true,
                })
            }
            Err(error) => Err(error_of(error)),
        }
    }

    /// [`crate::remote::Remote::commit_activity`].
    pub async fn commit(&self) -> RemoteResult<()> {
        match self.follower.lock().await.as_mut() {
            Some(follower) => follower.commit().map_err(error_of),
            None => Ok(()),
        }
    }

    async fn start(&self) -> RemoteResult<Follower> {
        Follower::start(self.client.clone(), self.cursor_file.clone(), None)
            .await
            .map_err(error_of)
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
}
