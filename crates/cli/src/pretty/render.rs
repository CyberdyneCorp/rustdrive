//! Termite views of results (visual-refresh V4): tables, key-value panels and lines of
//! styled words, each laid out by a headless Termite session at its natural width and encoded
//! by [`ansi::encode`](super::ansi::encode). Nothing is clipped: a line wider than the
//! terminal wraps there, as plain output does.
//!
//! Every function returns `None` when Termite cannot lay the result out (a frame holds at most
//! 65535 columns); the caller then prints the plain text.

use std::collections::BTreeMap;

use termite::{
    AttributedRichText, AttributedTextSpan, Color, Node, ProgressBar, RichText, Session, Size,
    Table, TableColumn, TableOptions, TableRow, TextAlign, TextAttributeOverrides, TextOverflow,
    TextSpan, TextStyle, Theme, Underline, Widget,
};

use super::ansi;
use super::text::{Line, Span, Tone};

/// The most cells one headless frame holds (Termite's limit); longer results render in
/// several frames.
const MAX_CELLS: usize = 1 << 20;
/// The most rows of one frame: Termite's layout grows faster than linearly with the node
/// count, so long listings render in frames of this many rows (measured: 4000 rows in one
/// frame take ten times as long as 1000).
const MAX_ROWS: usize = 256;
/// Spaces between table columns.
const COLUMN_GAP: u16 = 2;
/// The root node of every frame.
const ROOT: u64 = 1;
/// A panel's border and padding: one cell and one space on each side.
const PANEL_FRAME: usize = 4;
/// The widest progress bar: its track and percentage.
pub const PROGRESS_WIDTH: usize = 40;

/// Panels: a rounded border with the title in it.
const STYLESHEET: &str = "
    .panel { border: round ansi_blue; padding: 0 1; border-title-style: bold; }
";

/// How a table column aligns its cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    /// Numbers and sizes (assumed one cell per character).
    Right,
}

/// A table column: its header and alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column {
    pub header: &'static str,
    pub align: Align,
}

impl Column {
    pub const fn left(header: &'static str) -> Self {
        Self {
            header,
            align: Align::Left,
        }
    }

    pub const fn right(header: &'static str) -> Self {
        Self {
            header,
            align: Align::Right,
        }
    }
}

/// Lines of styled words, one after the other.
pub fn lines(lines: &[Line]) -> Option<String> {
    let width = lines.iter().map(|l| upper_width(l)).max().unwrap_or(0);
    let mut out = Vec::new();
    for chunk in lines.chunks(rows_per_frame(width)?) {
        let nodes = chunk
            .iter()
            .zip(ROOT + 1..)
            .map(|(line, key)| Node::attributed_text(key, rich(line)))
            .collect();
        out.push(render(width, chunk.len(), Node::column(ROOT, nodes))?);
    }
    Some(out.join("\n"))
}

/// A table with a bold header row; each row holds one span per column.
pub fn table(columns: &[Column], rows: &[Line]) -> Option<String> {
    let headers: Line = columns
        .iter()
        .map(|c| Span::new(c.header, Tone::Plain))
        .collect();
    let natural = natural_widths(&headers, rows);
    let align = |row: &Line| aligned(columns, &natural, row);
    let headers = align(&headers);
    let rows: Vec<Line> = rows.iter().map(align).collect();
    let widths = with_gaps(&natural);
    let width = table_width(&widths);
    // The first frame also holds the header row.
    let per_frame = rows_per_frame(width)?.saturating_sub(1).max(1);
    let mut chunks: Vec<&[Line]> = rows.chunks(per_frame).collect();
    if chunks.is_empty() {
        // No rows: the header alone.
        chunks.push(&[]);
    }
    let mut out = Vec::new();
    for (index, chunk) in chunks.into_iter().enumerate() {
        let header = (index == 0).then_some(&headers);
        let height = chunk.len() + usize::from(header.is_some());
        let table = build_table(&widths, header, chunk);
        out.push(render(
            width,
            height,
            Node::widget(ROOT, Widget::table(table)),
        )?);
    }
    Some(out.join("\n"))
}

/// A bordered panel titled `title`, with one `key  value` row per field.
pub fn panel(title: &str, fields: &[(&str, Span)]) -> Option<String> {
    let rows: Vec<Line> = fields
        .iter()
        .map(|(key, value)| vec![Span::new(*key, Tone::Key), value.clone()])
        .collect();
    let widths = with_gaps(&natural_widths(&[], &rows));
    // The last column's trailing space would pad the right side twice.
    let content = table_width(&widths).saturating_sub(1);
    // Termite puts a space on each side of the title.
    let inner = content.max(title.chars().count() + 2);
    let body = Node::widget(ROOT + 1, Widget::table(build_table(&widths, None, &rows)));
    let panel = Node::column(ROOT, vec![body])
        .class("panel")
        .with_border_title(RichText::plain(title));
    render(inner + PANEL_FRAME, rows.len() + 2, panel)
}

/// Termite's progress bar for `done` of `total` bytes, with its percentage, `width` cells
/// wide.
pub fn progress(done: u64, total: u64, width: usize) -> Option<String> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a fraction of a bar; nobody sees the lost bytes"
    )]
    let (done, total) = (done as f64, total as f64);
    let bar = ProgressBar::new(done.min(total), Some(total)).with_slots(true, true, false);
    render(width, 1, Node::progress_bar(ROOT, bar))
}

/// One headless frame of `root`, `width` x `rows`, as styled text.
fn render(width: usize, rows: usize, root: Node) -> Option<String> {
    let size = Size {
        columns: u16::try_from(width.max(1)).ok()?,
        rows: u16::try_from(rows.max(1)).ok()?,
    };
    let theme = Theme {
        text: termite::Style::default(),
        ..Theme::default()
    };
    let mut session = Session::headless(size, theme).ok()?;
    session.set_stylesheet(STYLESHEET).ok()?;
    session.submit(root).ok()?;
    let frame = session.draw().ok()?;
    Some(ansi::encode(&frame))
}

/// How many rows of `width` cells one frame holds; `None` when not even one does.
fn rows_per_frame(width: usize) -> Option<usize> {
    let rows = MAX_CELLS / width.max(1);
    (rows > 0).then(|| rows.min(MAX_ROWS))
}

/// A width no narrower than `line` displays in: a character takes at most two cells. Lines
/// are trimmed after rendering, so the estimate costs only frame size.
fn upper_width(line: &[Span]) -> usize {
    line.iter().map(|s| s.text.chars().count() * 2).sum()
}

/// Each column's display width as Termite measures it: the widest of its header and cells.
fn natural_widths(headers: &[Span], rows: &[Line]) -> Vec<u16> {
    let count = rows.iter().map(Vec::len).chain([headers.len()]).max();
    let keys = 0..u64::try_from(count.unwrap_or(0)).unwrap_or(0);
    let columns = keys
        .clone()
        .map(|index| TableColumn {
            key: key(index),
            header: span_text(headers, index),
            width: 0,
            footer: None,
        })
        .collect();
    let table = Table::new(columns, table_rows(rows), TableOptions::default())
        .with_auto_columns(keys.map(key));
    table.columns().iter().map(|c| c.width).collect()
}

/// The widths with the gap after every column but the last.
fn with_gaps(natural: &[u16]) -> Vec<u16> {
    let last = natural.len().saturating_sub(1);
    natural
        .iter()
        .enumerate()
        .map(|(index, width)| {
            // Termite pads one space after each cell already.
            let gap = if index < last { COLUMN_GAP - 1 } else { 0 };
            width.saturating_add(gap)
        })
        .collect()
}

/// The cells a table of these column widths takes, with Termite's one space after each.
fn table_width(widths: &[u16]) -> usize {
    widths.iter().map(|w| usize::from(*w) + 1).sum()
}

fn build_table(widths: &[u16], header: Option<&Line>, rows: &[Line]) -> Table {
    let columns = (0..)
        .zip(widths)
        .map(|(index, width)| TableColumn {
            key: key(index),
            header: header.map_or_else(String::new, |h| span_text(h, index)),
            width: *width,
            footer: None,
        })
        .collect();
    let mut cells = BTreeMap::new();
    for (row, line) in (0..).zip(rows) {
        for (index, span) in (0..).zip(line) {
            cells.insert((key(row), key(index)), vec![attributed(span)]);
        }
    }
    let options = TableOptions {
        height: u16::try_from(rows.len() + usize::from(header.is_some())).unwrap_or(u16::MAX),
        header: header.is_some(),
        ..TableOptions::default()
    };
    Table::new(columns, table_rows(rows), options)
        .with_attributed_cells(cells)
        .with_cursor_visible(false)
}

fn table_rows(rows: &[Line]) -> Vec<TableRow> {
    (0..)
        .zip(rows)
        .map(|(row, line)| {
            let cells = (0..).zip(line).map(|(i, s)| (key(i), s.text.clone()));
            TableRow::new(key(row), cells)
        })
        .collect()
}

/// Table column and row keys, which start at 1.
fn key(index: u64) -> u64 {
    index + 1
}

fn span_text(spans: &[Span], index: u64) -> String {
    usize::try_from(index)
        .ok()
        .and_then(|i| spans.get(i))
        .map(|s| s.text.clone())
        .unwrap_or_default()
}

/// `row` with the cells of right-aligned columns padded on the left to the column's width.
fn aligned(columns: &[Column], widths: &[u16], row: &[Span]) -> Line {
    row.iter()
        .zip(columns.iter().zip(widths))
        .map(|(span, (column, width))| match column.align {
            Align::Left => span.clone(),
            Align::Right => Span::new(
                format!("{:>width$}", span.text, width = usize::from(*width)),
                span.tone,
            ),
        })
        .collect()
}

fn rich(line: &[Span]) -> AttributedRichText {
    AttributedRichText::new(line.iter().map(attributed).collect())
        .with_flow(TextAlign::Start, TextOverflow::Clip)
}

fn attributed(span: &Span) -> AttributedTextSpan {
    let (style, attributes) = look(span.tone);
    AttributedTextSpan {
        span: TextSpan::plain(span.text.clone()).styled(style),
        attributes,
    }
}

/// The theme: what each tone looks like.
fn look(tone: Tone) -> (TextStyle, TextAttributeOverrides) {
    let (foreground, bold, dim) = match tone {
        Tone::Plain => (None, None, None),
        Tone::Strong => (None, Some(true), None),
        Tone::Muted => (None, None, Some(true)),
        Tone::Key | Tone::Link => (Some(Color::Cyan), None, None),
        Tone::Folder => (Some(Color::Indexed(12)), Some(true), None),
        Tone::Good => (Some(Color::Indexed(2)), Some(true), None),
        Tone::Warn => (Some(Color::Indexed(3)), Some(true), None),
        Tone::Bad => (Some(Color::Indexed(1)), Some(true), None),
        Tone::Literal => (Some(Color::Indexed(2)), None, None),
        Tone::Number => (Some(Color::Indexed(3)), None, None),
    };
    let style = TextStyle {
        foreground,
        bold,
        ..TextStyle::default()
    };
    let attributes = TextAttributeOverrides {
        dim,
        underline: (tone == Tone::Link).then_some(Underline::Single),
        ..TextAttributeOverrides::default()
    };
    (style, attributes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pretty::{strip, visible};

    fn row(cells: &[(&str, Tone)]) -> Line {
        cells.iter().map(|(t, tone)| Span::new(*t, *tone)).collect()
    }

    #[test]
    fn a_table_has_a_bold_header_aligned_columns_and_styled_cells() {
        let columns = [Column::left("NAME"), Column::right("SIZE")];
        let rows = [
            row(&[("docs/", Tone::Folder), ("-", Tone::Muted)]),
            row(&[("a.txt", Tone::Plain), ("1.2 KiB", Tone::Plain)]),
        ];
        let text = table(&columns, &rows).unwrap();
        assert_eq!(
            visible(&text),
            "[1]NAME      SIZE[/]\n[1;94]docs/[/]  [2]      -[/]\na.txt  1.2 KiB"
        );
    }

    #[test]
    fn an_empty_table_is_its_header() {
        let text = table(&[Column::left("ID"), Column::left("ROLE")], &[]).unwrap();
        assert_eq!(visible(&text), "[1]ID  ROLE[/]");
    }

    #[test]
    fn a_panel_is_bordered_and_titled_with_aligned_keys() {
        let text = panel(
            "rustdrive",
            &[
                ("user", Span::plain("alice")),
                ("organization", Span::muted("0000")),
            ],
        )
        .unwrap();
        assert_eq!(
            strip(&text),
            "╭ rustdrive ──────────╮\n│ user          alice │\n│ organization  0000  │\n╰─────────────────────╯"
        );
        assert!(visible(&text).contains("[36]user[/]"), "{text:?}");
    }

    #[test]
    fn lines_keep_wide_characters_and_their_order() {
        let text = lines(&[
            row(&[("granted", Tone::Good), (" 報告.pdf", Tone::Plain)]),
            vec![],
            row(&[("next", Tone::Link)]),
        ])
        .unwrap();
        assert_eq!(visible(&text), "[1;32]granted[/] 報告.pdf\n\n[4;36]next[/]");
    }

    #[test]
    fn long_results_render_in_several_frames() {
        assert_eq!(rows_per_frame(2), Some(MAX_ROWS));
        assert_eq!(rows_per_frame(MAX_CELLS), Some(1));
        assert_eq!(rows_per_frame(MAX_CELLS + 1), None);
        let rows: Vec<Line> = (0..600).map(|n| vec![Span::plain(n.to_string())]).collect();
        let text = lines(&rows).unwrap();
        assert_eq!(text.lines().count(), 600);
        assert_eq!(text.lines().nth(300), Some("300"));
        let columns = [Column::left("N")];
        let text = table(&columns, &rows).unwrap();
        assert_eq!(text.lines().count(), 601, "one header");
        assert_eq!(strip(text.lines().nth(257).unwrap_or_default()), "256");
    }

    #[test]
    fn a_line_too_wide_for_a_frame_falls_back() {
        let wide = "x".repeat(usize::from(u16::MAX));
        assert_eq!(lines(&[vec![Span::plain(wide)]]), None);
    }

    #[test]
    fn the_progress_bar_is_termites() {
        let bar = strip(&progress(1, 4, PROGRESS_WIDTH).unwrap());
        assert!(bar.ends_with(" 25%"), "{bar}");
        assert!(bar.starts_with('━'), "{bar}");
    }
}
