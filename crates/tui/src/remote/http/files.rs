//! The browser's panes: the personal drive and folder listings over `/v1/drives` and
//! `/v1/files`, and local directories from the disk.

use std::path::PathBuf;

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::{Drive, DriveKind};
use rustdrive_client::types::files::{File, FileKind, ListFilesQuery};
use rustdrive_client::{Client, collect_all};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::remote::{
    EntryKind, LocalEntry, LocalFolder, RemoteEntry, RemoteError, RemoteFolder, RemoteResult,
};

/// The largest page the list endpoints serve.
const PAGE_SIZE: u16 = 1000;

/// The root folder of the caller's personal drive: the personal drive they own among the
/// drives they can read.
pub(super) async fn personal_root(client: &Client) -> RemoteResult<RemoteFolder> {
    let subject = client.get_me().await?.subject;
    let drives = collect_all(|page_token| {
        let query = PageQuery {
            page_size: Some(PAGE_SIZE),
            page_token,
        };
        async move { client.list_drives(&query).await }
    })
    .await?;
    let drive = own_personal_drive(drives, &subject).ok_or(RemoteError::NotFound)?;
    Ok(RemoteFolder {
        id: drive.root_id,
        name: drive.name,
        parent: None,
    })
}

fn own_personal_drive(drives: Vec<Drive>, subject: &str) -> Option<Drive> {
    drives
        .into_iter()
        .find(|d| d.kind == DriveKind::Personal && d.owner.as_deref() == Some(subject))
}

/// Every child of `folder`, folders first. The server lists only what the caller can read.
pub(super) async fn list_folder(client: &Client, folder: Uuid) -> RemoteResult<Vec<RemoteEntry>> {
    let query = ListFilesQuery {
        parent_id: Some(folder),
        page_size: Some(PAGE_SIZE),
        ..ListFilesQuery::default()
    };
    let files = collect_all(|page_token| {
        let query = ListFilesQuery {
            page_token,
            ..query.clone()
        };
        async move { client.list_files(&query).await }
    })
    .await?;
    Ok(files.into_iter().map(entry).collect())
}

fn entry(file: File) -> RemoteEntry {
    RemoteEntry {
        id: file.id,
        name: file.name,
        kind: match file.kind {
            FileKind::Folder => EntryKind::Folder,
            FileKind::File => EntryKind::File,
            FileKind::Shortcut => EntryKind::Shortcut,
        },
        size: file.size,
        modified: file.modified_at,
        version: file.current_version_id,
        // The listing does not say whether a node is shared; the marker stays off rather than
        // costing one permission lookup per row (design D-4c.7 C13).
        shared: false,
    }
}

/// A local directory, directories first, then files, each by name. Entries whose name is not
/// UTF-8 are left out.
pub(super) fn list_local(path: PathBuf) -> RemoteResult<LocalFolder> {
    let local = |e: std::io::Error| RemoteError::Local {
        message: format!("{}: {e}", path.display()),
    };
    let mut entries = Vec::new();
    for item in std::fs::read_dir(&path).map_err(local)? {
        let item = item.map_err(local)?;
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        let metadata = item.metadata().map_err(local)?;
        entries.push(LocalEntry {
            name,
            is_dir: metadata.is_dir(),
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            modified: metadata.modified().ok().map(OffsetDateTime::from),
        });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Ok(LocalFolder { path, entries })
}

#[cfg(test)]
mod tests {
    use rustdrive_client::types::drives::Access;

    use super::*;

    fn drive(n: u128, kind: DriveKind, owner: Option<&str>) -> Drive {
        Drive {
            id: Uuid::from_u128(n),
            name: format!("drive {n}"),
            kind,
            root_id: Uuid::from_u128(n + 100),
            owner: owner.map(Into::into),
            access: Access::Read,
            created_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn the_personal_drive_is_the_callers_own() {
        let drives = vec![
            drive(1, DriveKind::Shared, None),
            drive(2, DriveKind::Personal, Some("someone-else")),
            drive(3, DriveKind::Personal, Some("me")),
        ];
        assert_eq!(
            own_personal_drive(drives.clone(), "me").map(|d| d.root_id),
            Some(Uuid::from_u128(103))
        );
        assert_eq!(own_personal_drive(drives, "guest"), None);
    }

    #[test]
    fn local_listings_put_directories_first_and_report_errors() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.txt"), b"hello").unwrap();
        std::fs::create_dir(dir.path().join("z-dir")).unwrap();
        std::fs::write(dir.path().join("a.txt"), b"").unwrap();
        let folder = list_local(dir.path().to_owned()).unwrap();
        let rows: Vec<_> = folder
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.is_dir, e.size))
            .collect();
        assert_eq!(
            rows,
            [("z-dir", true, 0), ("a.txt", false, 0), ("b.txt", false, 5)]
        );
        let missing = list_local(dir.path().join("missing"));
        assert!(matches!(missing, Err(RemoteError::Local { .. })));
    }
}
