//! `mv` (task 3.2): rename or move a node within its drive. A denial prints the server's
//! problem+json title and detail and exits 4.

use rustdrive_client::types::files::{File, FileKind, UpdateFileRequest};

use crate::args::MvArgs;
use crate::exit::{Exit, Failure};
use crate::output::Io;
use crate::remote::{Lookup, NodeView};
use crate::session::Context;

pub async fn run(args: MvArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    if args.source.drive != args.destination.drive {
        return Err(Failure::new(
            Exit::Usage,
            "`mv` stays within one drive; use `cp` and `rm` to move between drives",
        ));
    }
    if args.source.is_root() {
        return Err(Failure::new(Exit::Usage, "a drive's root cannot be moved"));
    }
    let mut connection = ctx.connect().await?;
    let node = connection.resolve(&args.source).await?;
    let destination = connection.lookup(&args.destination).await?;
    let request = move_request(&node, destination).map_err(|message| {
        Failure::new(Exit::Failure, format!("{}: {message}", args.destination))
    })?;
    let moved = connection
        .client
        .update_file(node.id, &request, Some(&node.etag))
        .await?;
    ctx.output.show(
        io,
        &NodeView::from(&moved),
        NodeView::display_name,
        NodeView::styled_name,
    )
}

/// The change that puts `node` at the destination: into an existing folder under its own
/// name, or at a new path. Only what differs is sent.
fn move_request(node: &File, destination: Lookup) -> Result<UpdateFileRequest, &'static str> {
    let (parent, name) = match destination {
        Lookup::Found(folder) if folder.kind == FileKind::Folder => (folder.id, None),
        Lookup::Found(_) => return Err("already exists"),
        Lookup::Missing { parent, name } => (parent.id, Some(name)),
    };
    if parent == node.id {
        return Err("cannot move a folder into itself");
    }
    Ok(UpdateFileRequest {
        name: name.filter(|n| *n != node.name),
        parent_id: Some(parent).filter(|p| Some(*p) != node.parent_id),
        ..UpdateFileRequest::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::OffsetDateTime;
    use uuid::Uuid;

    fn node(id: u128, name: &str, kind: FileKind, parent: Option<u128>) -> File {
        File {
            id: Uuid::from_u128(id),
            name: name.into(),
            kind,
            drive_id: Uuid::nil(),
            parent_id: parent.map(Uuid::from_u128),
            mime_type: None,
            size: 0,
            etag: "e".into(),
            current_version_id: None,
            shortcut_target_id: None,
            description: None,
            starred: false,
            trashed: false,
            trashed_at: None,
            confidential: false,
            has_thumbnail: false,
            can_describe: false,
            created_by: "alice".into(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            modified_at: OffsetDateTime::UNIX_EPOCH,
            labels: None,
            metadata: None,
        }
    }

    #[test]
    fn a_rename_sends_only_the_name() {
        let file = node(2, "a.txt", FileKind::File, Some(1));
        let parent = node(1, "docs", FileKind::Folder, None);
        let request = move_request(
            &file,
            Lookup::Missing {
                parent,
                name: "b.txt".into(),
            },
        )
        .unwrap();
        assert_eq!(request.name.as_deref(), Some("b.txt"));
        assert_eq!(request.parent_id, None);
    }

    #[test]
    fn a_move_into_a_folder_keeps_the_name() {
        let file = node(2, "a.txt", FileKind::File, Some(1));
        let folder = node(3, "archive", FileKind::Folder, Some(1));
        let request = move_request(&file, Lookup::Found(folder)).unwrap();
        assert_eq!(request.name, None);
        assert_eq!(request.parent_id, Some(Uuid::from_u128(3)));
    }

    #[test]
    fn an_existing_file_or_the_node_itself_is_refused() {
        let file = node(2, "a.txt", FileKind::File, Some(1));
        let other = node(4, "b.txt", FileKind::File, Some(1));
        assert_eq!(
            move_request(&file, Lookup::Found(other)).unwrap_err(),
            "already exists"
        );
        let folder = node(5, "f", FileKind::Folder, Some(1));
        assert!(move_request(&folder, Lookup::Found(folder.clone())).is_err());
    }
}
