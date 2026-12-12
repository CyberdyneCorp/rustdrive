//! `ls` (task 3.2): a folder's children, or one file. `--json` prints an array of
//! [`NodeView`]s either way.

use rustdrive_client::types::files::FileKind;
use time::format_description::well_known::Rfc3339;

use crate::args::LsArgs;
use crate::exit::Failure;
use crate::output::Io;
use crate::pretty::{self, Column, Line, Span, human_size};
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
    ctx.output.show(
        io,
        &nodes,
        |nodes| render(nodes, args.long),
        |nodes| styled(nodes, args.long),
    )
}

/// The columns of `ls -l` on a terminal.
const LONG_COLUMNS: [Column; 5] = [
    Column::left("TYPE"),
    Column::right("SIZE"),
    Column::left("MODIFIED"),
    Column::left("ID"),
    Column::left("NAME"),
];

fn render(nodes: &[NodeView], long: bool) -> String {
    let lines: Vec<String> = if long {
        nodes.iter().map(long_line).collect()
    } else {
        nodes.iter().map(NodeView::display_name).collect()
    };
    lines.join("\n")
}

/// Names, folders in bold blue; with `-l` a table with human sizes and dim IDs and times.
fn styled(nodes: &[NodeView], long: bool) -> Option<String> {
    if long {
        let rows: Vec<Line> = nodes.iter().map(long_row).collect();
        pretty::table(&LONG_COLUMNS, &rows)
    } else {
        let names: Vec<Line> = nodes.iter().map(|n| vec![n.name_span()]).collect();
        pretty::lines(&names)
    }
}

/// `<kind> <size> <modified> <id> <name>`.
fn long_line(node: &NodeView) -> String {
    format!(
        "{:<4} {:>12} {} {} {}",
        kind(node),
        node.size,
        modified(node),
        node.id,
        node.display_name()
    )
}

fn long_row(node: &NodeView) -> Line {
    let size = if node.is_folder() {
        Span::muted("-")
    } else {
        Span::plain(human_size(node.size))
    };
    vec![
        Span::plain(kind(node)),
        size,
        Span::muted(modified(node)),
        Span::muted(node.id.to_string()),
        node.name_span(),
    ]
}

fn kind(node: &NodeView) -> &'static str {
    match node.kind {
        FileKind::File => "file",
        FileKind::Folder => "dir",
        FileKind::Shortcut => "link",
    }
}

fn modified(node: &NodeView) -> String {
    node.modified_at
        .format(&Rfc3339)
        .unwrap_or_else(|_| node.modified_at.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pretty::visible;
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

    #[test]
    fn styled_listings_color_folders() {
        let nodes = [
            node("docs", FileKind::Folder, 0),
            node("a.txt", FileKind::File, 3),
        ];
        let text = styled(&nodes, false).unwrap();
        assert_eq!(visible(&text), "[1;94]docs/[/]\na.txt");
    }

    /// How long styling a 200-entry folder both ways (`ls` and `ls -l`) takes.
    fn time_styling_a_200_entry_listing() -> std::time::Duration {
        let nodes: Vec<NodeView> = (0..200)
            .map(|n| node(&format!("file-{n}.txt"), FileKind::File, n * 1000))
            .collect();
        let started = std::time::Instant::now();
        assert!(styled(&nodes, true).is_some());
        assert!(styled(&nodes, false).is_some());
        started.elapsed()
    }

    /// A smoke check for every build: unoptimized Termite layout is several times slower than
    /// a release build, and shared CI runners are slower still, so the bound is generous.
    #[test]
    fn styling_a_200_entry_listing_finishes_within_a_second() {
        let elapsed = time_styling_a_200_entry_listing();
        assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    }

    /// Visual-refresh V4: styling may add at most 50 ms to `ls`. Termite does no work before a
    /// printer runs, so the added time is this rendering. Release builds only, in the
    /// `styling-budget` job of cli.yml (`cargo test --release -- --ignored`). Measured
    /// 2026-12-12 on an Apple M-series laptop: about 10 ms in release, 70 ms in debug.
    #[test]
    #[ignore = "a release-build timing; cli.yml job styling-budget runs it"]
    fn styling_a_200_entry_listing_takes_under_50_ms() {
        let elapsed = time_styling_a_200_entry_listing();
        assert!(
            elapsed < std::time::Duration::from_millis(50),
            "{elapsed:?} (the budget is for release builds: run with --release)"
        );
    }

    #[test]
    fn styled_long_listings_are_a_table_with_human_sizes() {
        let nodes = [
            node("docs", FileKind::Folder, 0),
            node("a.txt", FileKind::File, 1234),
        ];
        let id = Uuid::nil();
        let at = "1970-01-01T00:00:00Z";
        let text = styled(&nodes, true).unwrap();
        assert_eq!(
            visible(&text),
            format!(
                "[1]TYPE     SIZE  MODIFIED              ID                                    NAME[/]\n\
                 dir   [2]      -[/]  [2]{at}[/]  [2]{id}[/]  [1;94]docs/[/]\n\
                 file  1.2 KiB  [2]{at}[/]  [2]{id}[/]  a.txt"
            )
        );
    }
}
