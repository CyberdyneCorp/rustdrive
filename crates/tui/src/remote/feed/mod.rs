//! The change-feed area of [`crate::remote::Remote`] (decisions D-4c.7 C10 and K6, K7): the
//! activity feed. The in-memory fake implements it in `remote/fake.rs` and `remote/fake/feed.rs`,
//! the REST client in `remote/http/feed.rs`.

use async_trait::async_trait;

use super::{ActivityBatch, RemoteResult};

#[async_trait]
pub trait FeedRemote: Send + Sync {
    /// The next change-feed events after the activity feed's persisted cursor (decision
    /// D-4c.7 C10), waiting while the feed is quiet. The same events come back until
    /// [`FeedRemote::commit_activity`], so a restart in between loses nothing. An empty batch
    /// means nothing arrived for a while: ask again.
    async fn next_activity(&self) -> RemoteResult<ActivityBatch>;

    /// Persists the cursor after the batch [`FeedRemote::next_activity`] handed out last.
    async fn commit_activity(&self) -> RemoteResult<()>;
}
