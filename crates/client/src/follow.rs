//! Following the change feed by polling (decision D-4b.5 C12), shared by `rustdrive changes
//! --follow` and the TUI's activity feed until phase 5 brings server-sent events.
//!
//! A [`Follower`] polls `GET /v1/changes` from a cursor kept in a [`CursorFile`]. When the feed
//! is up to date and quiet it waits between polls, 1 s doubling to at most 10 s, and goes back
//! to 1 s once changes arrive. The cursor moves on disk only when the caller
//! [`commit`](Follower::commit)s a batch it has handled, so a restart continues after the last
//! handled change with no gap and no duplicate. A cursor older than the feed's retention window
//! is [`FollowError::CursorExpired`]; [`Follower::resync`] restarts from the feed's end.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustdrive_api_types::ErrorCode;
use rustdrive_api_types::changes::{Change, ListChangesQuery};
use uuid::Uuid;

use crate::local_files::{self, BaseDir};
use crate::{Client, Error};

/// First wait after a quiet, up-to-date poll.
pub const MIN_BACKOFF: Duration = Duration::from_secs(1);
/// Longest wait between polls.
pub const MAX_BACKOFF: Duration = Duration::from_secs(10);

/// Why following stopped.
#[derive(Debug, thiserror::Error)]
pub enum FollowError {
    /// 410 `cursor_expired`: the stored cursor is older than the retention window. A full
    /// resync is needed; [`Follower::resync`] restarts at the current end of the feed.
    #[error("the change-feed cursor has expired; a full resync is needed")]
    CursorExpired,
    #[error("change-feed cursor file: {0}")]
    Cursor(#[from] io::Error),
    #[error(transparent)]
    Api(Error),
}

impl From<Error> for FollowError {
    fn from(error: Error) -> Self {
        if error.status() == Some(410) || error.code() == Some(ErrorCode::CursorExpired) {
            Self::CursorExpired
        } else {
            Self::Api(error)
        }
    }
}

/// The waits between quiet polls: 1 s, 2 s, 4 s, 8 s, then 10 s until [`Backoff::reset`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self { next: MIN_BACKOFF }
    }
}

impl Backoff {
    /// The wait to use now; the following one doubles, up to [`MAX_BACKOFF`].
    pub fn next_wait(&mut self) -> Duration {
        let wait = self.next;
        self.next = (wait * 2).min(MAX_BACKOFF);
        wait
    }

    pub fn reset(&mut self) {
        self.next = MIN_BACKOFF;
    }
}

/// A file holding one change-feed cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorFile {
    path: PathBuf,
}

impl CursorFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `$XDG_STATE_HOME/rustdrive/cursor-<tenant>[-<label>]` (else under `~/.local/state`).
    /// The label keeps followers apart: a drive ID for `changes --follow --drive`, `tui` for
    /// the TUI's activity feed. Characters other than ASCII letters, digits, `-` and `_`
    /// become `_`.
    pub fn default_for(tenant: &str, label: Option<&str>) -> Option<Self> {
        local_files::rustdrive_path(BaseDir::State, &cursor_file_name(tenant, label)).map(Self::new)
    }

    /// [`CursorFile::default_for`]'s file name in `dir` instead of the default state directory
    /// (tests, and callers that keep their state elsewhere).
    pub fn in_dir(dir: &Path, tenant: &str, label: Option<&str>) -> Self {
        Self::new(dir.join(cursor_file_name(tenant, label)))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> io::Result<Option<String>> {
        let Some(bytes) = local_files::read_optional(&self.path)? else {
            return Ok(None);
        };
        let text =
            String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let cursor = text.trim();
        Ok((!cursor.is_empty()).then(|| cursor.to_owned()))
    }

    pub fn save(&self, cursor: &str) -> io::Result<()> {
        local_files::write_private(&self.path, cursor.as_bytes())
    }

    pub fn clear(&self) -> io::Result<()> {
        local_files::remove_optional(&self.path)
    }
}

fn cursor_file_name(tenant: &str, label: Option<&str>) -> String {
    let mut name = format!("cursor-{}", sanitize(tenant));
    if let Some(label) = label {
        name.push('-');
        name.push_str(&sanitize(label));
    }
    name
}

fn sanitize(part: &str) -> String {
    part.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Polls the change feed from a persisted cursor.
#[derive(Debug)]
pub struct Follower {
    client: Client,
    cursor_file: CursorFile,
    drive_id: Option<Uuid>,
    page_size: Option<u16>,
    /// The cursor after the last committed batch (what the cursor file holds).
    cursor: String,
    /// The cursor after the batch handed out but not committed yet.
    pending: Option<String>,
    backoff: Backoff,
}

impl Follower {
    /// Continues from the cursor file, or, when it holds none, from the current end of the feed
    /// (that start is saved at once, so a restart does not skip what happened in between).
    pub async fn start(
        client: Client,
        cursor_file: CursorFile,
        drive_id: Option<Uuid>,
    ) -> Result<Self, FollowError> {
        let cursor = if let Some(cursor) = cursor_file.load()? {
            cursor
        } else {
            let start = client.start_cursor().await?.cursor;
            cursor_file.save(&start)?;
            start
        };
        Ok(Self {
            client,
            cursor_file,
            drive_id,
            page_size: None,
            cursor,
            pending: None,
            backoff: Backoff::default(),
        })
    }

    /// Asks for at most `page_size` changes per request (the server's default otherwise).
    #[must_use]
    pub fn with_page_size(mut self, page_size: u16) -> Self {
        self.page_size = Some(page_size);
        self
    }

    /// The committed cursor.
    pub fn cursor(&self) -> &str {
        &self.cursor
    }

    /// The next non-empty batch of changes, waiting with backoff while the feed is quiet.
    /// Call [`Follower::commit`] once the batch is handled; until then, calling again hands out
    /// the same changes.
    pub async fn next_batch(&mut self) -> Result<Vec<Change>, FollowError> {
        self.pending = None;
        loop {
            let query = ListChangesQuery {
                cursor: self.cursor.clone(),
                drive_id: self.drive_id,
                page_size: self.page_size,
            };
            let page = self.client.list_changes(&query).await?;
            if !page.changes.is_empty() {
                self.backoff.reset();
                self.pending = Some(page.next_cursor);
                return Ok(page.changes);
            }
            // Nothing to hand out: the cursor can move at once.
            self.advance(page.next_cursor)?;
            if page.up_to_date {
                tokio::time::sleep(self.backoff.next_wait()).await;
            } else {
                self.backoff.reset();
            }
        }
    }

    /// Saves the cursor after the batch last returned by [`Follower::next_batch`].
    pub fn commit(&mut self) -> Result<(), FollowError> {
        match self.pending.take() {
            Some(cursor) => self.advance(cursor),
            None => Ok(()),
        }
    }

    /// Restarts at the current end of the feed after [`FollowError::CursorExpired`]; changes
    /// in between are not delivered, so the caller resynchronizes its view first.
    pub async fn resync(&mut self) -> Result<(), FollowError> {
        let start = self.client.start_cursor().await?.cursor;
        self.pending = None;
        self.backoff.reset();
        self.advance(start)
    }

    fn advance(&mut self, cursor: String) -> Result<(), FollowError> {
        if cursor != self.cursor {
            self.cursor_file.save(&cursor)?;
            self.cursor = cursor;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_to_ten_seconds_and_resets() {
        let mut backoff = Backoff::default();
        let waits: Vec<u64> = (0..6).map(|_| backoff.next_wait().as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 10, 10]);
        backoff.reset();
        assert_eq!(backoff.next_wait(), MIN_BACKOFF);
    }

    #[test]
    fn cursor_file_names_are_safe() {
        assert_eq!(cursor_file_name("t-1", None), "cursor-t-1");
        assert_eq!(cursor_file_name("t-1", Some("tui")), "cursor-t-1-tui");
        assert_eq!(cursor_file_name("../etc", Some("a/b")), "cursor-___etc-a_b");
        let file = CursorFile::in_dir(Path::new("/state"), "t-1", Some("tui"));
        assert_eq!(file.path(), Path::new("/state/cursor-t-1-tui"));
    }

    #[test]
    fn the_cursor_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let file = CursorFile::new(dir.path().join("state").join("cursor-t"));
        assert_eq!(file.load().unwrap(), None);
        file.save("abc").unwrap();
        assert_eq!(file.load().unwrap().as_deref(), Some("abc"));
        file.clear().unwrap();
        assert_eq!(file.load().unwrap(), None);
    }
}
