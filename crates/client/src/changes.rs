//! The change feed (`/v1/changes`). Follow `nextCursor` (always present) to keep in sync; a
//! cursor older than the retention window fails with 410 `cursor_expired`.

use reqwest::Method;
use rustdrive_api_types::changes::{ChangeList, ListChangesQuery, StartCursor, WatchChangesQuery};

use crate::client::Client;
use crate::content::ByteStream;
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

    /// `GET /v1/changes/watch` (`watchChanges`): the raw Server-Sent Events stream, resumed
    /// after `last_event_id` when given. The client's follower keeps polling `listChanges`
    /// (phase 5, decision C24); this is for callers that parse the stream themselves.
    pub async fn watch_changes(
        &self,
        query: &WatchChangesQuery,
        last_event_id: Option<&str>,
    ) -> Result<ByteStream> {
        let mut builder = self
            .request(Method::GET, &["v1", "changes", "watch"])
            .query(query)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(id) = last_event_id {
            builder = builder.header("last-event-id", id);
        }
        Ok(ByteStream::new(self.send(builder).await?))
    }
}
