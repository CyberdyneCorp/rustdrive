//! Search (`GET /v1/files?q=`, operation `listFiles`).

use rustdrive_api_types::files::{FileList, ListFilesQuery};

use crate::client::Client;
use crate::error::Result;

impl Client {
    /// `GET /v1/files?q=...` (`listFiles`): the files and folders matching a filter-language
    /// query, from every drive and share the caller reads. `query.q` must be set and
    /// `query.parent_id` not; `trashed` and `foldersFirst` do not apply (use the `trashed`
    /// term). A query that does not parse is 400 `invalid_query` with its `offset`.
    pub async fn search_files(&self, query: &ListFilesQuery) -> Result<FileList> {
        self.list_files(query).await
    }
}
