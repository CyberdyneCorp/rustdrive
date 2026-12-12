//! How admin screens color and mark text. Every color of the Admin section comes from
//! [`Tone`], so a theme (K15) maps these few tones, not each screen. A tone always comes with a
//! glyph or word as well, so state never rests on color alone.

use termite::{Color, Node, RichText, TextSpan, TextStyle, TextTarget};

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

const GREEN: Color = Color::Rgb(94, 204, 140);
const AMBER: Color = Color::Rgb(230, 176, 64);
const RED: Color = Color::Rgb(240, 98, 98);
const GREY: Color = Color::Rgb(140, 148, 160);
const BLUE: Color = Color::Rgb(120, 172, 255);
/// The selected row's background.
pub const SELECTED: Color = Color::Rgb(38, 58, 96);
/// The selected row of a pane without focus.
pub const SELECTED_IDLE: Color = Color::Rgb(52, 56, 64);

impl Tone {
    pub fn style(self) -> TextStyle {
        let (foreground, bold) = match self {
            Self::Plain => (None, None),
            Self::Ok => (Some(GREEN), None),
            Self::Warn => (Some(AMBER), None),
            Self::Bad => (Some(RED), Some(true)),
            Self::Muted => (Some(GREY), None),
            Self::Accent => (Some(BLUE), Some(true)),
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
