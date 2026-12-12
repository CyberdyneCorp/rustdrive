//! From `drive:/path` arguments to nodes: the drive by name, then one folder listing per path
//! segment. Names match exactly; trashed nodes are never found.

use rustdrive_client::collect_all;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::{Drive, DriveKind};
use rustdrive_client::types::files::{File, FileKind, ListFilesQuery};
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::exit::{Exit, Failure};
use crate::paths::RemotePath;
use crate::pretty::{self, Span, Tone};
use crate::session::Connection;

/// Children fetched per listing request (the API's maximum).
const PAGE_SIZE: u16 = 1000;

/// Where a path leads.
#[derive(Debug, Clone)]
pub enum Lookup {
    /// The node exists.
    Found(File),
    /// It does not, but its parent folder does.
    Missing { parent: File, name: String },
}

impl Connection {
    /// The drive a path names: the caller's personal drive for `drive`, else the shared drive
    /// of that name.
    pub async fn drive(&mut self, name: &str) -> Result<Drive, Failure> {
        let drives = collect_all(|page_token| {
            let query = PageQuery {
                page_size: Some(PAGE_SIZE),
                page_token,
            };
            let client = &self.client;
            async move { client.list_drives(&query).await }
        })
        .await?;
        let subject = self.me().await?.subject.clone();
        pick_drive(drives, name, &subject)
    }

    /// The node at `path`; a missing one is an error naming the path.
    pub async fn resolve(&mut self, path: &RemotePath) -> Result<File, Failure> {
        match self.lookup(path).await? {
            Lookup::Found(file) => Ok(file),
            Lookup::Missing { .. } => Err(no_such(path)),
        }
    }

    /// The node at `path`, or its parent folder when only the last segment is missing.
    pub async fn lookup(&mut self, path: &RemotePath) -> Result<Lookup, Failure> {
        let drive = self.drive(&path.drive).await?;
        let mut node = self.client.get_file(drive.root_id).await?;
        let Some((last, folders)) = path.segments.split_last() else {
            return Ok(Lookup::Found(node));
        };
        for name in folders {
            node = self
                .child(&node, name)
                .await?
                .ok_or_else(|| no_such(path))?;
        }
        Ok(match self.child(&node, last).await? {
            Some(file) => Lookup::Found(file),
            None => Lookup::Missing {
                parent: node,
                name: last.clone(),
            },
        })
    }

    /// The live children of `folder`, folders first, by name.
    pub async fn children(&self, folder: Uuid, trashed: bool) -> Result<Vec<File>, Failure> {
        let client = &self.client;
        let files = collect_all(|page_token| {
            let query = ListFilesQuery {
                parent_id: Some(folder),
                trashed: trashed.then_some(true),
                page_size: Some(PAGE_SIZE),
                page_token,
                ..ListFilesQuery::default()
            };
            async move { client.list_files(&query).await }
        })
        .await?;
        Ok(files)
    }

    async fn child(&self, folder: &File, name: &str) -> Result<Option<File>, Failure> {
        if folder.kind != FileKind::Folder {
            return Err(Failure::new(
                Exit::Failure,
                format!("`{}` is not a folder", folder.name),
            ));
        }
        let children = self.children(folder.id, false).await?;
        Ok(children.into_iter().find(|child| child.name == name))
    }
}

fn pick_drive(drives: Vec<Drive>, name: &str, subject: &str) -> Result<Drive, Failure> {
    let personal = name == crate::paths::PERSONAL_DRIVE;
    let mut matching = drives.into_iter().filter(|d| {
        if personal {
            d.kind == DriveKind::Personal && d.owner.as_deref() == Some(subject)
        } else {
            d.kind == DriveKind::Shared && d.name == name
        }
    });
    let drive = matching.next().ok_or_else(|| {
        Failure::new(
            Exit::Failure,
            format!("no drive named `{name}`; `drive` is your personal drive"),
        )
    })?;
    if matching.next().is_some() {
        return Err(Failure::new(
            Exit::Failure,
            format!("several shared drives are named `{name}`"),
        ));
    }
    Ok(drive)
}

/// "no such file or folder", naming the path.
pub fn no_such(path: &RemotePath) -> Failure {
    Failure::new(Exit::Failure, format!("{path}: no such file or folder"))
}

/// A node as `ls --json`, `cp --json` and `mv --json` print it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeView {
    pub id: Uuid,
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub modified_at: OffsetDateTime,
}

impl From<&File> for NodeView {
    fn from(file: &File) -> Self {
        Self {
            id: file.id,
            name: file.name.clone(),
            kind: file.kind,
            size: file.size,
            mime_type: file.mime_type.clone(),
            modified_at: file.modified_at,
        }
    }
}

impl NodeView {
    pub fn is_folder(&self) -> bool {
        self.kind == FileKind::Folder
    }

    /// The name, with `/` after a folder's.
    pub fn display_name(&self) -> String {
        if self.is_folder() {
            format!("{}/", self.name)
        } else {
            self.name.clone()
        }
    }

    /// The display name, folders in bold blue and shortcuts like links.
    pub fn name_span(&self) -> Span {
        let tone = match self.kind {
            FileKind::Folder => Tone::Folder,
            FileKind::Shortcut => Tone::Link,
            FileKind::File => Tone::Plain,
        };
        Span::new(self.display_name(), tone)
    }

    /// The display name, styled: what `mv` and `cp` print on a terminal.
    pub fn styled_name(&self) -> Option<String> {
        pretty::line(vec![self.name_span()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_client::types::drives::Access;

    fn drive(kind: DriveKind, name: &str, owner: Option<&str>) -> Drive {
        Drive {
            id: Uuid::new_v4(),
            name: name.into(),
            kind,
            root_id: Uuid::new_v4(),
            owner: owner.map(Into::into),
            access: Access::Read,
            created_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn drive_is_the_callers_personal_drive_and_other_names_shared_drives() {
        let mine = drive(DriveKind::Personal, "My Drive", Some("alice"));
        let theirs = drive(DriveKind::Personal, "My Drive", Some("bob"));
        let team = drive(DriveKind::Shared, "Team", None);
        let all = vec![theirs.clone(), mine.clone(), team.clone()];
        assert_eq!(pick_drive(all.clone(), "drive", "alice").unwrap(), mine);
        assert_eq!(pick_drive(all.clone(), "Team", "alice").unwrap(), team);
        let missing = pick_drive(all.clone(), "Other", "alice").unwrap_err();
        assert!(
            missing.message.contains("no drive named `Other`"),
            "{missing}"
        );
        // A shared drive named `My Drive` is not the personal drive, and vice versa.
        assert!(pick_drive(all, "My Drive", "alice").is_err());
    }

    #[test]
    fn two_shared_drives_of_one_name_are_ambiguous() {
        let drives = vec![
            drive(DriveKind::Shared, "Team", None),
            drive(DriveKind::Shared, "Team", None),
        ];
        let err = pick_drive(drives, "Team", "alice").unwrap_err();
        assert!(err.message.contains("several"), "{err}");
    }
}
