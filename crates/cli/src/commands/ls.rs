//! `ls` (task 3.2): a folder's children, or one file. `--json` prints an array of
//! [`NodeView`]s either way.

use rustdrive_client::types::files::FileKind;
use time::format_description::well_known::Rfc3339;

use crate::args::LsArgs;
use crate::exit::Failure;
use crate::output::Io;
use crate::remote::NodeView;
use crate::session::Context;

pub async fn run(args: LsArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let mut connection = ctx.connect().await?;
    let node = connection.resolve(&args.path).await?;
    let nodes: Vec<NodeView> = if node.kind == FileKind::Folder {
        let children = connection.children(node.id, args.trashed).await?;
        children.iter().map(NodeView::from).collect()
    } else {
        vec![NodeView::from(&node)]
    };
    if nodes.is_empty() && !ctx.output.json {
        return Ok(());
    }
    ctx.output
        .print(io, &nodes, |nodes| render(nodes, args.long))
}

fn render(nodes: &[NodeView], long: bool) -> String {
    let lines: Vec<String> = if long {
        nodes.iter().map(long_line).collect()
    } else {
        nodes.iter().map(NodeView::display_name).collect()
    };
    lines.join("\n")
}

/// `<kind> <size> <modified> <id> <name>`.
fn long_line(node: &NodeView) -> String {
    let kind = match node.kind {
        FileKind::File => "file",
        FileKind::Folder => "dir",
        FileKind::Shortcut => "link",
    };
    let modified = node
        .modified_at
        .format(&Rfc3339)
        .unwrap_or_else(|_| node.modified_at.to_string());
    format!(
        "{kind:<4} {:>12} {modified} {} {}",
        node.size,
        node.id,
        node.display_name()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::OffsetDateTime;
    use uuid::Uuid;

    fn node(name: &str, kind: FileKind, size: u64) -> NodeView {
        NodeView {
            id: Uuid::nil(),
            name: name.into(),
            kind,
            size,
            mime_type: None,
            modified_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn short_listing_marks_folders() {
        let nodes = [
            node("docs", FileKind::Folder, 0),
            node("a.txt", FileKind::File, 3),
        ];
        assert_eq!(render(&nodes, false), "docs/\na.txt");
    }

    #[test]
    fn long_listing_shows_kind_size_time_and_id() {
        let line = render(&[node("a.txt", FileKind::File, 1234)], true);
        assert_eq!(
            line,
            format!(
                "file         1234 1970-01-01T00:00:00Z {} a.txt",
                Uuid::nil()
            )
        );
    }
}
