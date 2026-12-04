//! The change feed (`/v1/changes`). Follow `nextCursor` (always present) to keep in sync; a
//! cursor older than the retention window fails with 410 `cursor_expired`.

use reqwest::Method;
use rustdrive_api_types::changes::{ChangeList, ListChangesQuery, StartCursor};

use crate::client::Client;
use crate::error::Result;

impl Client {
    /// `GET /v1/changes/start-cursor` (`startCursor`): a cursor at the current end of the feed.
    pub async fn start_cursor(&self) -> Result<StartCursor> {
        self.json(self.request(Method::GET, &["v1", "changes", "start-cursor"]))
            .await
    }

    /// `GET /v1/changes` (`listChanges`): changes after the cursor, in commit order.
    pub async fn list_changes(&self, query: &ListChangesQuery) -> Result<ChangeList> {
        self.json(self.request(Method::GET, &["v1", "changes"]).query(query))
            .await
    }
}
