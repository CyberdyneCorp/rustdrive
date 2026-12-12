//! Styled human output on Termite (visual-refresh V4; decision D10, reversed). A printer
//! builds [`text::Line`]s and hands them to [`render`], which lays them out as a Termite node
//! tree (a table, a key-value panel or lines of styled words) in a headless session and
//! encodes the frame with SGR escape sequences ([`ansi`]).
//!
//! Styling is used only where [`detect::Styling`] says so; otherwise every command prints the
//! plain text of earlier releases, byte for byte. `--json` is never styled.

pub mod ansi;
pub mod detect;
pub mod json;
pub mod progress;
pub mod render;
pub mod text;

pub use detect::{ColorChoice, Styling, Terminal};
pub use json::json;
pub use progress::Progress;
pub use render::{Column, lines, panel, table};
pub use text::{Line, Span, Tone, human_size};

/// The prefix of an error on stderr.
const ERROR_PREFIX: &str = "error: ";

/// One line of styled words.
pub fn line(spans: Line) -> Option<String> {
    lines(&[spans])
}

/// `error: <message>` with the prefix in red, for stderr; further lines are indented under
/// the message.
pub fn error(message: &str) -> Option<String> {
    let indent = " ".repeat(ERROR_PREFIX.len());
    let out: Vec<Line> = message
        .split('\n')
        .enumerate()
        .map(|(index, text)| match index {
            0 => vec![Span::new(ERROR_PREFIX, Tone::Bad), Span::plain(text)],
            _ => vec![Span::plain(format!("{indent}{text}"))],
        })
        .collect();
    lines(&out)
}

/// `styled` with its escape sequences made readable for snapshots: `\x1b[0;1;32m` becomes
/// `[1;32]` and the reset `\x1b[0m` becomes `[/]`.
#[cfg(test)]
pub(crate) fn visible(styled: &str) -> String {
    let mut out = String::new();
    let mut rest = styled;
    while let Some(start) = rest.find("\x1b[") {
        out.push_str(&rest[..start]);
        let sequence = &rest[start + 2..];
        let end = sequence.find('m').unwrap_or(sequence.len());
        let parameters = &sequence[..end];
        let parameters = parameters.strip_prefix("0;").unwrap_or(parameters);
        out.push('[');
        out.push_str(if parameters == "0" { "/" } else { parameters });
        out.push(']');
        rest = sequence.get(end + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// `styled` without its escape sequences: the text a person reads.
#[cfg(test)]
pub(crate) fn strip(styled: &str) -> String {
    let mut out = String::new();
    let mut chars = styled.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            let _ = chars.by_ref().find(|c| *c == 'm');
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_have_a_red_prefix_and_indented_lines() {
        let text = error("cannot reach the server\nretry later").unwrap();
        assert_eq!(
            visible(&text),
            "[1;31]error: [/]cannot reach the server\n       retry later"
        );
    }

    #[test]
    fn snapshots_make_escape_sequences_readable() {
        assert_eq!(visible("\x1b[0;1;32mok\x1b[0m done"), "[1;32]ok[/] done");
    }
}
