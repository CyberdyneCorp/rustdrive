//! How admin screens color and mark text. Every color of the Admin section comes from
//! [`Tone`], so a theme (K15) maps these few tones, not each screen. A tone always comes with a
//! glyph or word as well, so state never rests on color alone.

use std::cell::Cell;

use termite::{Color, Node, RichText, TextSpan, TextStyle, TextTarget};

use crate::theme::{Palette, Theme, palette};

/// What a piece of text means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Plain,
    /// Healthy, done, allowed.
    Ok,
    /// Needs attention soon: queued work, a disabled switch, a partial answer.
    Warn,
    /// Failed, dead, refused, dangerous.
    Bad,
    /// Secondary detail: timestamps, hints, counts.
    Muted,
    /// Titles, links and the focused field.
    Accent,
    /// Emphasis without a meaning of its own.
    Strong,
}

/// The colors of the tones and of the selected row, from the active theme's palette (K15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tones {
    ok: Color,
    warn: Color,
    bad: Color,
    muted: Color,
    accent: Color,
    selected: Color,
    selected_idle: Color,
}

impl Tones {
    fn of(palette: &Palette) -> Self {
        Self {
            ok: palette.success.color(),
            warn: palette.warning.color(),
            bad: palette.danger.color(),
            muted: palette.muted.color(),
            accent: palette.accent.color(),
            selected: palette.selected.color(),
            selected_idle: palette.border.color(),
        }
    }
}

thread_local! {
    /// The palette the section is being drawn in; see [`with_palette`].
    static TONES: Cell<Tones> = Cell::new(Tones::of(&palette(Theme::default())));
}

/// Draws the Admin section in `palette`: every [`Tone`] and selected row built inside `draw`
/// takes its colors from it. The root's view calls this around the section's view, so the
/// screens need no palette argument.
pub fn with_palette<T>(palette: &Palette, draw: impl FnOnce() -> T) -> T {
    let previous = TONES.with(|tones| tones.replace(Tones::of(palette)));
    let drawn = draw();
    TONES.with(|tones| tones.set(previous));
    drawn
}

thread_local! {
    /// The columns the table being drawn may use; see [`with_width`].
    static WIDTH: Cell<Option<u16>> = const { Cell::new(None) };
}

/// Draws with `width` columns for the tables built inside `draw`: a cell that would run past
/// them ends in `…` (see [`super::list::List::view`]). The root's view sets the page's width;
/// a screen that splits the page sets each pane's.
pub fn with_width<T>(width: u16, draw: impl FnOnce() -> T) -> T {
    let previous = WIDTH.with(|cell| cell.replace(Some(width)));
    let drawn = draw();
    WIDTH.with(|cell| cell.set(previous));
    drawn
}

/// The columns set by [`with_width`], if any.
pub fn width() -> Option<u16> {
    WIDTH.with(Cell::get)
}

fn tones() -> Tones {
    TONES.with(Cell::get)
}

/// The selected row's background: brighter in the focused pane.
pub fn selected(focused: bool) -> Color {
    let tones = tones();
    if focused {
        tones.selected
    } else {
        tones.selected_idle
    }
}

impl Tone {
    pub fn style(self) -> TextStyle {
        let tones = tones();
        let (foreground, bold) = match self {
            Self::Plain => (None, None),
            Self::Ok => (Some(tones.ok), None),
            Self::Warn => (Some(tones.warn), None),
            Self::Bad => (Some(tones.bad), Some(true)),
            Self::Muted => (Some(tones.muted), None),
            Self::Accent => (Some(tones.accent), Some(true)),
            Self::Strong => (None, Some(true)),
        };
        TextStyle {
            foreground,
            background: None,
            bold,
        }
    }

    /// The glyph that says the same as the color.
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Ok => "●",
            Self::Warn => "▲",
            Self::Bad => "✖",
            Self::Muted => "○",
            Self::Plain | Self::Accent | Self::Strong => "•",
        }
    }
}

pub fn span(text: impl Into<String>, tone: Tone) -> TextSpan {
    TextSpan::plain(text).styled(tone.style())
}

/// `text` as an OSC 8 link to `url` (K17). Secrets are never links.
pub fn link(text: impl Into<String>, url: &str) -> TextSpan {
    span(text, Tone::Accent).targeted(TextTarget::Link(url.to_owned()))
}

/// A glyph and a word in one tone, such as `✖ dead`.
pub fn badge(word: &str, tone: Tone) -> String {
    format!("{} {word}", tone.glyph())
}

pub fn line(key: u64, spans: Vec<TextSpan>) -> Node {
    Node::rich_text(key, RichText::new(spans))
}

/// A screen's title line: the name, then what it holds, such as `Jobs  12 shown · dead`.
pub fn heading(key: u64, title: &str, detail: &str) -> Node {
    let mut spans = vec![span(title, Tone::Accent)];
    if !detail.is_empty() {
        spans.push(span(format!("  {detail}"), Tone::Muted));
    }
    line(key, spans)
}

/// A blank row.
pub fn gap(key: u64) -> Node {
    Node::label(key, "")
}

/// A column of rows with keys handed out in order from a screen's base key.
#[derive(Debug)]
pub struct Lines {
    base: u64,
    next: u64,
    nodes: Vec<Node>,
}

impl Lines {
    pub fn new(base: u64) -> Self {
        Self {
            base,
            next: base + 1,
            nodes: Vec::new(),
        }
    }

    /// The key the next row gets.
    pub fn key(&mut self) -> u64 {
        let key = self.next;
        self.next += 1;
        key
    }

    pub fn spans(&mut self, spans: Vec<TextSpan>) {
        let key = self.key();
        self.nodes.push(line(key, spans));
    }

    pub fn text(&mut self, text: impl Into<String>, tone: Tone) {
        self.spans(vec![span(text, tone)]);
    }

    pub fn blank(&mut self) {
        let key = self.key();
        self.nodes.push(gap(key));
    }

    /// A rule under a title.
    pub fn rule(&mut self, width: usize) {
        self.text("─".repeat(width), Tone::Muted);
    }

    /// A node built with the next key, such as a table.
    pub fn node(&mut self, build: impl FnOnce(u64) -> Node) {
        let key = self.key();
        self.nodes.push(build(key));
    }

    pub fn column(self) -> Node {
        Node::column(self.base, self.nodes)
    }
}
