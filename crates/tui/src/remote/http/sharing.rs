//! The share modal's calls: grants (`/v1/files/{id}/permissions`), share links
//! (`/v1/files/{id}/links`, `/v1/links/{id}`) and file requests (`/v1/folders/{id}/requests`,
//! `/v1/requests/{id}`). The server decides every change; a denial arrives as `Forbidden` and
//! nothing is changed.

use rustdrive_client::types::file_requests::{
    CreateFileRequestRequest, FileRequest, UpdateFileRequestRequest,
};
use rustdrive_client::types::links::{self, CreateLinkRequest};
use rustdrive_client::types::sharing::{
    CreatePermissionRequest, Permission, ShareRole, Subject, SubjectType,
};
use rustdrive_client::types::{MAX_PAGE_SIZE, PageQuery};
use rustdrive_client::{Client, collect_all};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::remote::{
    CreatedFileRequest, CreatedLink, FileRequestRow, Grant, GrantRole, LinkRole, NewFileRequest,
    NewGrant, NewLink, RemoteResult, ShareLink, SubjectKind, expiry_after,
};

pub async fn list_grants(client: &Client, node: Uuid) -> RemoteResult<Vec<Grant>> {
    let all = collect_all(|page_token| {
        let query = page(page_token);
        async move { client.list_permissions(node, &query).await }
    })
    .await?;
    Ok(all.iter().map(grant).collect())
}

pub async fn add_grant(client: &Client, node: Uuid, new: NewGrant) -> RemoteResult<Grant> {
    let request = CreatePermissionRequest {
        subject: Subject {
            kind: subject_type(new.subject_kind),
            id: new.subject,
        },
        role: share_role(new.role),
    };
    Ok(grant(&client.create_permission(node, &request).await?))
}

pub async fn remove_grant(client: &Client, node: Uuid, grant: Uuid) -> RemoteResult<()> {
    Ok(client.delete_permission(node, grant).await?)
}

pub async fn list_links(client: &Client, node: Uuid) -> RemoteResult<Vec<ShareLink>> {
    let all = collect_all(|page_token| {
        let query = page(page_token);
        async move { client.list_links(node, &query).await }
    })
    .await?;
    Ok(all.iter().map(share_link).collect())
}

pub async fn create_link(client: &Client, node: Uuid, new: NewLink) -> RemoteResult<CreatedLink> {
    let request = link_request(new, OffsetDateTime::now_utc())?;
    let created = client.create_link(node, &request).await?;
    Ok(CreatedLink {
        link: share_link(&created.link),
        url: created.url,
    })
}

pub async fn revoke_link(client: &Client, link: Uuid) -> RemoteResult<()> {
    Ok(client.revoke_link(link).await?)
}

pub async fn list_file_requests(
    client: &Client,
    folder: Uuid,
) -> RemoteResult<Vec<FileRequestRow>> {
    let all = collect_all(|page_token| {
        let query = page(page_token);
        async move { client.list_file_requests(folder, &query).await }
    })
    .await?;
    Ok(all.iter().map(request_row).collect())
}

pub async fn create_file_request(
    client: &Client,
    folder: Uuid,
    new: NewFileRequest,
) -> RemoteResult<CreatedFileRequest> {
    let request = CreateFileRequestRequest {
        title: new.title,
        expires_at: expires_at(new.expires_in_days, OffsetDateTime::now_utc())?,
        ..CreateFileRequestRequest::default()
    };
    let created = client.create_file_request(folder, &request).await?;
    Ok(CreatedFileRequest {
        request: request_row(&created.request),
        url: created.url,
    })
}

/// Closes the request (`closed: true`); its uploads stay.
pub async fn close_file_request(client: &Client, request: Uuid) -> RemoteResult<()> {
    let close = UpdateFileRequestRequest {
        closed: Some(true),
        ..UpdateFileRequestRequest::default()
    };
    client.update_file_request(request, &close).await?;
    Ok(())
}

fn page(page_token: Option<String>) -> PageQuery {
    PageQuery {
        page_size: Some(MAX_PAGE_SIZE),
        page_token,
    }
}

/// The wire form of the link form, its relative expiry counted from `now`.
fn link_request(new: NewLink, now: OffsetDateTime) -> RemoteResult<CreateLinkRequest> {
    Ok(CreateLinkRequest {
        role: match new.role {
            LinkRole::View => links::LinkRole::View,
            LinkRole::Comment => links::LinkRole::Comment,
            LinkRole::Edit => links::LinkRole::Edit,
        },
        expires_at: expires_at(new.expires_in_days, now)?,
        password: new.password.map(|p| p.expose().to_owned()),
        max_downloads: new.max_downloads,
    })
}

fn expires_at(days: Option<u32>, now: OffsetDateTime) -> RemoteResult<Option<OffsetDateTime>> {
    days.map(|days| expiry_after(now, days)).transpose()
}

fn grant(permission: &Permission) -> Grant {
    Grant {
        id: permission.id,
        subject_kind: match permission.subject.kind {
            SubjectType::User => SubjectKind::User,
            SubjectType::Group => SubjectKind::Group,
            SubjectType::Org => SubjectKind::Org,
        },
        subject: permission.subject.id.clone(),
        role: match permission.role {
            ShareRole::Viewer => GrantRole::Viewer,
            ShareRole::Commenter => GrantRole::Commenter,
            ShareRole::Editor => GrantRole::Editor,
            ShareRole::Owner => GrantRole::Owner,
        },
        inherited: permission.inherited_from.is_some(),
    }
}

fn subject_type(kind: SubjectKind) -> SubjectType {
    match kind {
        SubjectKind::User => SubjectType::User,
        SubjectKind::Group => SubjectType::Group,
        SubjectKind::Org => SubjectType::Org,
    }
}

fn share_role(role: GrantRole) -> ShareRole {
    match role {
        GrantRole::Viewer => ShareRole::Viewer,
        GrantRole::Commenter => ShareRole::Commenter,
        GrantRole::Editor => ShareRole::Editor,
        GrantRole::Owner => ShareRole::Owner,
    }
}

fn share_link(link: &links::ShareLink) -> ShareLink {
    ShareLink {
        id: link.id,
        role: match link.role {
            links::LinkRole::View => LinkRole::View,
            links::LinkRole::Comment => LinkRole::Comment,
            links::LinkRole::Edit => LinkRole::Edit,
        },
        expires_at: link.expires_at,
        has_password: link.has_password,
        max_downloads: link.max_downloads,
        downloads: link.downloads,
        revoked: link.revoked_at.is_some(),
    }
}

fn request_row(request: &FileRequest) -> FileRequestRow {
    FileRequestRow {
        id: request.id,
        title: request.title.clone(),
        expires_at: request.expires_at,
        closed: request.closed_at.is_some(),
        uploads: request.upload_count,
    }
}

#[cfg(test)]
mod tests {
    use time::Duration;

    use super::*;
    use crate::remote::{RemoteError, Secret};

    #[test]
    fn the_link_form_becomes_a_request_with_an_absolute_expiry() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let request = link_request(
            NewLink {
                role: LinkRole::View,
                expires_in_days: Some(7),
                password: Some(Secret::new("pw")),
                max_downloads: Some(3),
            },
            now,
        )
        .unwrap();
        assert_eq!(request.role, links::LinkRole::View);
        assert_eq!(request.expires_at, Some(now + Duration::days(7)));
        assert_eq!(request.password.as_deref(), Some("pw"));
        assert_eq!(request.max_downloads, Some(3));
        let bare = link_request(
            NewLink {
                role: LinkRole::Edit,
                expires_in_days: None,
                password: None,
                max_downloads: None,
            },
            now,
        )
        .unwrap();
        assert_eq!((bare.expires_at, bare.password), (None, None));
    }

    #[test]
    fn an_expiry_past_the_last_representable_date_is_rejected_not_a_panic() {
        let form = NewLink {
            role: LinkRole::View,
            expires_in_days: Some(u32::MAX),
            password: None,
            max_downloads: None,
        };
        let refused = link_request(form, OffsetDateTime::now_utc());
        assert!(
            matches!(refused, Err(RemoteError::Rejected { status: 422, .. })),
            "{refused:?}"
        );
        let refused = expires_at(Some(u32::MAX), OffsetDateTime::now_utc());
        assert!(matches!(
            refused,
            Err(RemoteError::Rejected { status: 422, .. })
        ));
    }

    #[test]
    fn inherited_permissions_are_marked() {
        let permission = |inherited_from| Permission {
            id: Uuid::nil(),
            subject: Subject {
                kind: SubjectType::Group,
                id: "eng".into(),
            },
            role: ShareRole::Editor,
            inherited_from,
            granted_by: "owner".into(),
            granted_at: OffsetDateTime::UNIX_EPOCH,
        };
        let direct = grant(&permission(None));
        assert_eq!(
            (direct.subject_kind, direct.subject.as_str(), direct.role),
            (SubjectKind::Group, "eng", GrantRole::Editor)
        );
        assert!(!direct.inherited);
        assert!(grant(&permission(Some(Uuid::nil()))).inherited);
    }

    #[test]
    fn roles_and_subjects_round_trip_to_the_wire() {
        for kind in [SubjectKind::User, SubjectKind::Group, SubjectKind::Org] {
            let back = grant(&Permission {
                id: Uuid::nil(),
                subject: Subject {
                    kind: subject_type(kind),
                    id: String::new(),
                },
                role: share_role(GrantRole::Commenter),
                inherited_from: None,
                granted_by: String::new(),
                granted_at: OffsetDateTime::UNIX_EPOCH,
            });
            assert_eq!((back.subject_kind, back.role), (kind, GrantRole::Commenter));
        }
    }

    #[test]
    fn revoked_links_and_closed_requests_are_marked() {
        let link = links::ShareLink {
            id: Uuid::nil(),
            file_id: Uuid::nil(),
            role: links::LinkRole::Comment,
            expires_at: None,
            has_password: false,
            max_downloads: Some(2),
            downloads: 1,
            created_by: "me".into(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            revoked_at: Some(OffsetDateTime::UNIX_EPOCH),
        };
        let row = share_link(&link);
        assert!(row.revoked);
        assert_eq!((row.role, row.downloads), (LinkRole::Comment, 1));
        let request = FileRequest {
            id: Uuid::nil(),
            folder_id: Uuid::nil(),
            title: "Receipts".into(),
            instructions: None,
            max_file_bytes: None,
            max_files: None,
            max_total_bytes: None,
            allowed_mime_types: Vec::new(),
            require_sign_in: false,
            expires_at: None,
            closed_at: Some(OffsetDateTime::UNIX_EPOCH),
            upload_count: 4,
            total_bytes: 10,
            created_by: "me".into(),
            created_at: OffsetDateTime::UNIX_EPOCH,
        };
        let row = request_row(&request);
        assert!(row.closed);
        assert_eq!(row.uploads, 4);
    }
}
