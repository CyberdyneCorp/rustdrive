//! A Termite [`Frame`] as text with SGR escape sequences (visual-refresh V4): one line per
//! row, trailing blank cells trimmed and the style reset at the end of every styled line.
//! Termite paints frames but has no serializer for them.

use std::fmt::Write as _;

use termite::{Cell, Color, Frame, TextAttributes, Underline};

/// What one cell looks like, as far as SGR can say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Look {
    foreground: Color,
    background: Color,
    bold: bool,
    attributes: TextAttributes,
}

impl Look {
    fn of(cell: &Cell, attributes: TextAttributes) -> Self {
        Self {
            foreground: cell.style.foreground,
            background: cell.style.background,
            bold: cell.style.bold,
            attributes,
        }
    }

    fn plain(self) -> bool {
        self == Self::default()
    }

    /// Whether a space in this look shows anything.
    fn visible_when_blank(self) -> bool {
        self.background != Color::Default
            || self.attributes.reverse
            || self.attributes.underline != Underline::None
            || self.attributes.strike
    }

    /// The SGR parameters, after a reset.
    fn parameters(self) -> String {
        let a = self.attributes;
        let flags = [
            (self.bold, "1"),
            (a.dim, "2"),
            (a.italic, "3"),
            (a.underline != Underline::None, "4"),
            (a.reverse, "7"),
            (a.strike, "9"),
        ];
        let mut codes: Vec<String> = flags
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, code)| (*code).to_owned())
            .collect();
        codes.extend(color(self.foreground, 30));
        codes.extend(color(self.background, 40));
        codes.join(";")
    }
}

/// The SGR parameters of `color`; `base` is 30 for the foreground, 40 for the background.
fn color(color: Color, base: u8) -> Option<String> {
    let extended = base + 8;
    Some(match color {
        Color::Default => return None,
        Color::White => (base + 7).to_string(),
        Color::Cyan => (base + 6).to_string(),
        Color::Indexed(n @ 0..=7) => (base + n).to_string(),
        Color::Indexed(n @ 8..=15) => (base + 60 + n - 8).to_string(),
        Color::Indexed(n) => format!("{extended};5;{n}"),
        Color::Rgb(r, g, b) => format!("{extended};2;{r};{g};{b}"),
    })
}

/// The frame as styled text, rows joined by `\n` with no trailing line break.
pub fn encode(frame: &Frame) -> String {
    let size = frame.size();
    let lines: Vec<String> = (0..size.rows)
        .map(|row| encode_row(frame, row, size.columns))
        .collect();
    lines.join("\n")
}

fn encode_row(frame: &Frame, row: u16, columns: u16) -> String {
    let cells: Vec<(&Cell, Look)> = (0..columns)
        .filter_map(|column| {
            let cell = frame.cell(column, row)?;
            let attributes = frame.text_attributes(column, row).unwrap_or_default();
            Some((cell, Look::of(cell, attributes)))
        })
        .collect();
    let end = cells
        .iter()
        .rposition(|(cell, look)| !cell.symbol.trim().is_empty() || look.visible_when_blank())
        .map_or(0, |last| last + 1);
    let mut line = String::new();
    let mut current = Look::default();
    for (cell, look) in &cells[..end] {
        // A wide glyph's continuation column: the glyph already covers it.
        if cell.width == 0 {
            continue;
        }
        if *look != current {
            if look.plain() {
                line.push_str("\x1b[0m");
            } else {
                let _ = write!(line, "\x1b[0;{}m", look.parameters());
            }
            current = *look;
        }
        line.push_str(&cell.symbol);
    }
    if !current.plain() {
        line.push_str("\x1b[0m");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use termite::{Node, Session, Size, Theme};

    /// A frame of `nodes` in a `columns` x `rows` headless session with `css`.
    fn frame(columns: u16, rows: u16, css: &str, nodes: Vec<Node>) -> Frame {
        let theme = Theme {
            text: termite::Style::default(),
            ..Theme::default()
        };
        let mut session = Session::headless(Size { columns, rows }, theme).unwrap();
        session.set_stylesheet(css).unwrap();
        session.submit(Node::column(1, nodes)).unwrap();
        session.draw().unwrap()
    }

    #[test]
    fn plain_cells_are_plain_text_with_trailing_blanks_trimmed() {
        let frame = frame(
            12,
            3,
            "",
            vec![Node::label(2, "ls  -l"), Node::label(3, "two")],
        );
        assert_eq!(encode(&frame), "ls  -l\ntwo\n");
    }

    #[test]
    fn styles_are_sgr_sequences_reset_at_the_end_of_the_line() {
        let css = ".ok { color: green; bold: true; } .id { text-style: dim; }";
        let frame = frame(
            10,
            2,
            css,
            vec![
                Node::label(2, "granted").class("ok"),
                Node::label(3, "a1").class("id"),
            ],
        );
        let text = encode(&frame);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text:?}");
        assert!(lines[0].starts_with("\x1b[0;1;"), "{text:?}");
        assert!(lines[0].contains("granted\x1b[0m"), "{text:?}");
        assert_eq!(lines[1], "\x1b[0;2ma1\x1b[0m");
    }

    #[test]
    fn colors_cover_the_16_256_and_rgb_palettes() {
        assert_eq!(color(Color::Default, 30), None);
        assert_eq!(color(Color::Indexed(1), 30).as_deref(), Some("31"));
        assert_eq!(color(Color::Indexed(12), 30).as_deref(), Some("94"));
        assert_eq!(color(Color::Indexed(240), 30).as_deref(), Some("38;5;240"));
        assert_eq!(color(Color::Cyan, 40).as_deref(), Some("46"));
        assert_eq!(
            color(Color::Rgb(1, 2, 3), 40).as_deref(),
            Some("48;2;1;2;3")
        );
    }

    #[test]
    fn a_style_change_mid_line_resets_then_sets() {
        let look = Look {
            foreground: Color::Indexed(2),
            bold: true,
            ..Look::default()
        };
        assert_eq!(look.parameters(), "1;32");
        let dim_on_blue = Look {
            background: Color::Indexed(4),
            attributes: TextAttributes {
                dim: true,
                ..TextAttributes::default()
            },
            ..Look::default()
        };
        assert_eq!(dim_on_blue.parameters(), "2;44");
        assert!(dim_on_blue.visible_when_blank());
    }
}
