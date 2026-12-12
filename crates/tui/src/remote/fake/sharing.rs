//! The fake's sharing area (share modal): grants, share links and file requests per node.
//!
//! Like the server, it refuses roles a subject cannot hold (422), file requests on anything
//! but a folder (422), and anything about a node the caller cannot read (404). A caller without
//! share rights is simulated with [`FakeRemote::fail`] on the call, which then changes nothing.

use std::collections::HashMap;

use time::OffsetDateTime;
use uuid::Uuid;

use super::{Call, EPOCH, FakeRemote, Inner};
use crate::remote::{
    CreatedFileRequest, CreatedLink, EntryKind, FileRequestRow, Grant, GrantRole, NewFileRequest,
    NewGrant, NewLink, RemoteError, RemoteResult, ShareLink, SubjectKind, expiry_after,
};

/// Created links and file requests get URLs under this origin.
pub const FAKE_ORIGIN: &str = "https://drive.example";

#[derive(Debug, Default)]
pub(super) struct Sharing {
    grants: HashMap<Uuid, Vec<Grant>>,
    /// Every link with the node it shares.
    links: Vec<(Uuid, ShareLink)>,
    /// Every file request with its folder.
    requests: Vec<(Uuid, FileRequestRow)>,
    /// The form of the last link created.
    last_link: Option<NewLink>,
}

impl FakeRemote {
    /// Adds a direct grant on `node` and returns its ID.
    pub fn grant(&self, node: Uuid, grant: NewGrant) -> Uuid {
        self.lock().insert_grant(node, grant, false)
    }

    /// Adds a grant `node` inherits from a folder above it.
    pub fn inherited_grant(&self, node: Uuid, grant: NewGrant) -> Uuid {
        self.lock().insert_grant(node, grant, true)
    }

    /// The grants on `node`, as the server would list them.
    pub fn grants_of(&self, node: Uuid) -> Vec<Grant> {
        let inner = self.lock();
        inner.sharing.grants.get(&node).cloned().unwrap_or_default()
    }

    /// The links of `node`, revoked ones included.
    pub fn links_of(&self, node: Uuid) -> Vec<ShareLink> {
        let inner = self.lock();
        nodes_items(&inner.sharing.links, node)
    }

    /// The file requests of `folder`, closed ones included.
    pub fn requests_of(&self, folder: Uuid) -> Vec<FileRequestRow> {
        let inner = self.lock();
        nodes_items(&inner.sharing.requests, folder)
    }

    /// The form of the last link created.
    pub fn last_link(&self) -> Option<NewLink> {
        self.lock().sharing.last_link.clone()
    }

    pub(super) fn grants(&self, node: Uuid) -> RemoteResult<Vec<Grant>> {
        let inner = self.begin(Call::ListGrants(node))?;
        inner.readable(node)?;
        Ok(inner.sharing.grants.get(&node).cloned().unwrap_or_default())
    }

    pub(super) fn add(&self, node: Uuid, grant: NewGrant) -> RemoteResult<Grant> {
        let mut inner = self.begin(Call::AddGrant(node))?;
        inner.readable(node)?;
        check_role(grant.subject_kind, grant.role)?;
        let id = inner.insert_grant(node, grant, false);
        let grants = &inner.sharing.grants[&node];
        Ok(grants
            .iter()
            .find(|g| g.id == id)
            .cloned()
            .expect("just added"))
    }

    pub(super) fn remove(&self, node: Uuid, grant: Uuid) -> RemoteResult<()> {
        let mut inner = self.begin(Call::RemoveGrant(grant))?;
        inner.readable(node)?;
        let grants = inner.sharing.grants.entry(node).or_default();
        let before = grants.len();
        grants.retain(|g| g.inherited || g.id != grant);
        if grants.len() == before {
            return Err(RemoteError::NotFound);
        }
        Ok(())
    }

    pub(super) fn links(&self, node: Uuid) -> RemoteResult<Vec<ShareLink>> {
        let inner = self.begin(Call::ListLinks(node))?;
        inner.readable(node)?;
        Ok(nodes_items(&inner.sharing.links, node))
    }

    pub(super) fn new_link(&self, node: Uuid, form: NewLink) -> RemoteResult<CreatedLink> {
        let mut inner = self.begin(Call::CreateLink(node))?;
        inner.readable(node)?;
        let expires_at = expires_at(form.expires_in_days)?;
        let id = inner.id();
        let link = ShareLink {
            id,
            role: form.role,
            expires_at,
            has_password: form.password.as_ref().is_some_and(|p| !p.is_empty()),
            max_downloads: form.max_downloads,
            downloads: 0,
            revoked: false,
        };
        inner.sharing.links.push((node, link.clone()));
        inner.sharing.last_link = Some(form);
        Ok(CreatedLink {
            link,
            url: format!("{FAKE_ORIGIN}/s/link-{}", id.as_u128()),
        })
    }

    pub(super) fn revoke(&self, link: Uuid) -> RemoteResult<()> {
        let mut inner = self.begin(Call::RevokeLink(link))?;
        let at = position(&inner.sharing.links, |l| l.id == link)?;
        inner.readable(inner.sharing.links[at].0)?;
        inner.sharing.links[at].1.revoked = true;
        Ok(())
    }

    pub(super) fn requests(&self, folder: Uuid) -> RemoteResult<Vec<FileRequestRow>> {
        let inner = self.begin(Call::ListFileRequests(folder))?;
        inner.readable(folder)?;
        Ok(nodes_items(&inner.sharing.requests, folder))
    }

    pub(super) fn new_request(
        &self,
        folder: Uuid,
        form: NewFileRequest,
    ) -> RemoteResult<CreatedFileRequest> {
        let mut inner = self.begin(Call::CreateFileRequest(folder))?;
        if inner.readable(folder)?.kind != EntryKind::Folder {
            return Err(rejected("file requests need a folder"));
        }
        let expires_at = expires_at(form.expires_in_days)?;
        let id = inner.id();
        let request = FileRequestRow {
            id,
            title: form.title,
            expires_at,
            closed: false,
            uploads: 0,
        };
        inner.sharing.requests.push((folder, request.clone()));
        Ok(CreatedFileRequest {
            request,
            url: format!("{FAKE_ORIGIN}/r/request-{}", id.as_u128()),
        })
    }

    pub(super) fn close(&self, request: Uuid) -> RemoteResult<()> {
        let mut inner = self.begin(Call::CloseFileRequest(request))?;
        let at = position(&inner.sharing.requests, |r| r.id == request)?;
        inner.readable(inner.sharing.requests[at].0)?;
        inner.sharing.requests[at].1.closed = true;
        Ok(())
    }
}

impl Inner {
    fn insert_grant(&mut self, node: Uuid, grant: NewGrant, inherited: bool) -> Uuid {
        let id = self.id();
        self.sharing.grants.entry(node).or_default().push(Grant {
            id,
            subject_kind: grant.subject_kind,
            subject: grant.subject,
            role: grant.role,
            inherited,
        });
        id
    }
}

fn nodes_items<T: Clone>(items: &[(Uuid, T)], node: Uuid) -> Vec<T> {
    items
        .iter()
        .filter(|(owner, _)| *owner == node)
        .map(|(_, item)| item.clone())
        .collect()
}

/// Where the item `is` picks sits in `items`; 404 when there is none.
fn position<T>(items: &[(Uuid, T)], is: impl Fn(&T) -> bool) -> RemoteResult<usize> {
    items
        .iter()
        .position(|(_, item)| is(item))
        .ok_or(RemoteError::NotFound)
}

/// The fake's clock stands still at [`EPOCH`], so frames stay stable.
fn expires_at(days: Option<u32>) -> RemoteResult<Option<OffsetDateTime>> {
    let now = OffsetDateTime::from_unix_timestamp(EPOCH).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    days.map(|days| expiry_after(now, days)).transpose()
}

/// The server's rule: groups hold viewer or editor, the organization viewer only.
fn check_role(kind: SubjectKind, role: GrantRole) -> RemoteResult<()> {
    let allowed = match kind {
        SubjectKind::User => true,
        SubjectKind::Group => matches!(role, GrantRole::Viewer | GrantRole::Editor),
        SubjectKind::Org => role == GrantRole::Viewer,
    };
    if allowed {
        Ok(())
    } else {
        Err(rejected("this role cannot be granted to that subject"))
    }
}

fn rejected(message: &str) -> RemoteError {
    RemoteError::Rejected {
        status: 422,
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{DriveRemote, Secret};

    fn alice(role: GrantRole) -> NewGrant {
        NewGrant {
            subject_kind: SubjectKind::User,
            subject: "alice".into(),
            role,
        }
    }

    #[tokio::test]
    async fn grants_are_added_listed_and_only_direct_ones_removed() {
        let fake = FakeRemote::with_root("root");
        let file = fake.add_file(fake.root_id(), "a.txt", 1);
        let inherited = fake.inherited_grant(file, alice(GrantRole::Viewer));
        let added = fake
            .add_grant(file, alice(GrantRole::Editor))
            .await
            .unwrap();
        assert!(!added.inherited);
        assert_eq!(fake.list_grants(file).await.unwrap().len(), 2);
        assert_eq!(
            fake.remove_grant(file, inherited).await,
            Err(RemoteError::NotFound)
        );
        fake.remove_grant(file, added.id).await.unwrap();
        assert_eq!(fake.grants_of(file).len(), 1);
    }

    #[tokio::test]
    async fn roles_a_subject_cannot_hold_are_refused() {
        let fake = FakeRemote::with_root("root");
        let file = fake.add_file(fake.root_id(), "a.txt", 1);
        let org_editor = NewGrant {
            subject_kind: SubjectKind::Org,
            subject: "acme".into(),
            role: GrantRole::Editor,
        };
        let refused = fake.add_grant(file, org_editor).await;
        assert!(matches!(
            refused,
            Err(RemoteError::Rejected { status: 422, .. })
        ));
        assert_eq!(fake.grants_of(file), []);
    }

    #[tokio::test]
    async fn links_get_a_url_and_can_be_revoked() {
        let fake = FakeRemote::with_root("root");
        let file = fake.add_file(fake.root_id(), "a.txt", 1);
        let form = NewLink {
            role: crate::remote::LinkRole::View,
            expires_in_days: Some(7),
            password: Some(Secret::new("pw")),
            max_downloads: None,
        };
        let created = fake.create_link(file, form.clone()).await.unwrap();
        assert!(created.url.starts_with(FAKE_ORIGIN), "{}", created.url);
        assert!(created.link.has_password);
        assert_eq!(created.link.expires_at, expires_at(Some(7)).unwrap());
        assert_eq!(fake.last_link(), Some(form));
        fake.revoke_link(created.link.id).await.unwrap();
        assert!(fake.links_of(file)[0].revoked);
    }

    #[tokio::test]
    async fn file_requests_need_a_folder_and_can_be_closed() {
        let fake = FakeRemote::with_root("root");
        let folder = fake.add_folder(fake.root_id(), "inbox");
        let file = fake.add_file(fake.root_id(), "a.txt", 1);
        let form = |title: &str| NewFileRequest {
            title: title.into(),
            expires_in_days: None,
        };
        let refused = fake.create_file_request(file, form("x")).await;
        assert!(matches!(refused, Err(RemoteError::Rejected { .. })));
        let created = fake
            .create_file_request(folder, form("Receipts"))
            .await
            .unwrap();
        fake.close_file_request(created.request.id).await.unwrap();
        assert!(fake.list_file_requests(folder).await.unwrap()[0].closed);
    }

    #[tokio::test]
    async fn an_unrepresentable_expiry_is_rejected_and_nothing_is_created() {
        let fake = FakeRemote::with_root("root");
        let folder = fake.add_folder(fake.root_id(), "inbox");
        let link = NewLink {
            role: crate::remote::LinkRole::View,
            expires_in_days: Some(u32::MAX),
            password: None,
            max_downloads: None,
        };
        let refused = fake.create_link(folder, link).await;
        assert!(matches!(
            refused,
            Err(RemoteError::Rejected { status: 422, .. })
        ));
        let request = NewFileRequest {
            title: "x".into(),
            expires_in_days: Some(u32::MAX),
        };
        let refused = fake.create_file_request(folder, request).await;
        assert!(matches!(
            refused,
            Err(RemoteError::Rejected { status: 422, .. })
        ));
        assert_eq!(fake.links_of(folder), []);
        assert_eq!(fake.requests_of(folder), []);
    }

    #[tokio::test]
    async fn revoking_or_closing_on_a_node_no_longer_readable_is_not_found() {
        let fake = FakeRemote::with_root("root");
        let folder = fake.add_folder(fake.root_id(), "inbox");
        let link = NewLink {
            role: crate::remote::LinkRole::View,
            expires_in_days: None,
            password: None,
            max_downloads: None,
        };
        let link = fake.create_link(folder, link).await.unwrap().link.id;
        let request = NewFileRequest {
            title: "x".into(),
            expires_in_days: None,
        };
        let request = fake.create_file_request(folder, request).await.unwrap();
        for (entry, readable) in fake.lock().folders.values_mut().flatten() {
            if entry.id == folder {
                *readable = false;
            }
        }
        assert_eq!(fake.revoke_link(link).await, Err(RemoteError::NotFound));
        assert_eq!(
            fake.close_file_request(request.request.id).await,
            Err(RemoteError::NotFound)
        );
        assert!(!fake.links_of(folder)[0].revoked);
        assert!(!fake.requests_of(folder)[0].closed);
    }

    #[tokio::test]
    async fn a_denied_call_changes_nothing() {
        let fake = FakeRemote::with_root("root");
        let file = fake.add_file(fake.root_id(), "a.txt", 1);
        let denied = RemoteError::Forbidden {
            message: "you cannot share this".into(),
        };
        fake.fail(Call::AddGrant(file), denied.clone());
        assert_eq!(
            fake.add_grant(file, alice(GrantRole::Viewer)).await,
            Err(denied)
        );
        assert_eq!(fake.grants_of(file), []);
    }
}
