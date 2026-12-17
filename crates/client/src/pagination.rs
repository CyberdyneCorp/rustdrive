//! Following `nextPageToken` across the pages of a list endpoint.

use std::collections::HashSet;
use std::future::Future;

use rustdrive_api_types::admin::{AuditEntry, AuditPage, Job, JobList};
use rustdrive_api_types::annotations::{Annotation, AnnotationList};
use rustdrive_api_types::comments::{CommentThread, CommentThreadList};
use rustdrive_api_types::drives::{Drive, DriveList, DriveMember, DriveMemberList};
use rustdrive_api_types::file_requests::{FileRequest, FileRequestList};
use rustdrive_api_types::files::{File, FileList};
use rustdrive_api_types::labels::{Label, LabelList};
use rustdrive_api_types::legal_holds::{HeldTarget, HeldTargetList, LegalHold, LegalHoldList};
use rustdrive_api_types::links::{PublicNode, PublicShare, ShareLink, ShareLinkList};
use rustdrive_api_types::metadata::{MetadataSchema, MetadataSchemaList};
use rustdrive_api_types::sharing::{
    Group, GroupList, GroupMember, GroupMemberList, Permission, PermissionList, SharedItem,
    SharedWithMeList,
};
use rustdrive_api_types::versions::{Version, VersionList};

use crate::error::{Error, Result};

/// One page of a list endpoint: its items and the token of the next page (absent on the last).
pub trait Page {
    type Item;
    fn into_parts(self) -> (Vec<Self::Item>, Option<String>);
}

macro_rules! page {
    ($page:ty, $item:ty, $field:ident) => {
        impl Page for $page {
            type Item = $item;
            fn into_parts(self) -> (Vec<$item>, Option<String>) {
                (self.$field, self.next_page_token)
            }
        }
    };
}

page!(FileList, File, files);
page!(DriveList, Drive, drives);
page!(DriveMemberList, DriveMember, members);
page!(VersionList, Version, versions);
page!(AuditPage, AuditEntry, entries);
page!(JobList, Job, jobs);
page!(PermissionList, Permission, permissions);
page!(SharedWithMeList, SharedItem, items);
page!(GroupList, Group, groups);
page!(GroupMemberList, GroupMember, members);
page!(ShareLinkList, ShareLink, links);
page!(FileRequestList, FileRequest, requests);
page!(MetadataSchemaList, MetadataSchema, schemas);
page!(LabelList, Label, labels);
page!(AnnotationList, Annotation, annotations);
page!(CommentThreadList, CommentThread, threads);
page!(LegalHoldList, LegalHold, holds);
page!(HeldTargetList, HeldTarget, targets);
// The children of a folder opened through a share link.
page!(PublicShare, PublicNode, children);

/// Fetches every page and returns all items in order. `fetch` receives the page token to send
/// (`None` for the first page). Fails with [`Error::PageTokenRepeated`] when the server sends a
/// token it already sent, since following a cycle (`A -> B -> A`) would never end.
///
/// ```no_run
/// # async fn run(client: &rustdrive_client::Client, folder: uuid::Uuid) -> rustdrive_client::Result<()> {
/// use rustdrive_client::{collect_all, types::files::ListFilesQuery};
/// let query = ListFilesQuery {
///     parent_id: Some(folder),
///     page_size: Some(1000),
///     ..ListFilesQuery::default()
/// };
/// let files = collect_all(|page_token| {
///     let query = ListFilesQuery { page_token, ..query.clone() };
///     async move { client.list_files(&query).await }
/// })
/// .await?;
/// # Ok(()) }
/// ```
pub async fn collect_all<P, F, Fut>(mut fetch: F) -> Result<Vec<P::Item>>
where
    P: Page,
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = Result<P>>,
{
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut token = None;
    loop {
        let (mut page, next) = fetch(token).await?.into_parts();
        items.append(&mut page);
        let Some(next) = next else {
            return Ok(items);
        };
        if !seen.insert(next.clone()) {
            return Err(Error::PageTokenRepeated);
        }
        token = Some(next);
    }
}
