//! Small view helpers shared by the shell and the dashboard: styled text runs, panels with a
//! title, meters and skeletons. Pure functions of their arguments; colors come from the theme's
//! [`Palette`], so every view follows `Ctrl+t`.

use termite::{Node, RichText, TextOverflow, TextSpan, TextStyle, TextTarget};

use crate::theme::{Palette, Rgb};

/// One styled run of text.
pub fn span(text: impl Into<String>, color: Rgb) -> TextSpan {
    TextSpan::plain(text).styled(TextStyle {
        foreground: Some(color.color()),
        ..TextStyle::default()
    })
}

/// A bold run.
pub fn strong(text: impl Into<String>, color: Rgb) -> TextSpan {
    TextSpan::plain(text).styled(TextStyle {
        foreground: Some(color.color()),
        bold: Some(true),
        ..TextStyle::default()
    })
}

/// A run on a background, such as a key cap.
pub fn on(text: impl Into<String>, color: Rgb, background: Rgb) -> TextSpan {
    TextSpan::plain(text).styled(TextStyle {
        foreground: Some(color.color()),
        background: Some(background.color()),
        bold: Some(true),
    })
}

/// A run that is an OSC 8 hyperlink to `url` where links are on; plain text otherwise.
pub fn link(text: impl Into<String>, url: &str, color: Rgb, links: bool) -> TextSpan {
    let run = span(text, color);
    if links {
        run.targeted(TextTarget::Link(url.to_owned()))
    } else {
        run
    }
}

/// One line of runs, cut with an ellipsis when too long.
pub fn line(key: u64, spans: Vec<TextSpan>) -> Node {
    Node::rich_text(
        key,
        RichText {
            spans,
            overflow: TextOverflow::Ellipsis,
            rows: Some(1),
            ..RichText::default()
        },
    )
}

/// Text that wraps.
pub fn para(key: u64, spans: Vec<TextSpan>) -> Node {
    Node::rich_text(
        key,
        RichText {
            spans,
            ..RichText::default()
        },
    )
}

/// A bordered panel titled `title`, with `children` stacked inside.
pub fn panel(key: u64, title: &str, children: Vec<Node>, p: &Palette) -> Node {
    Node::column(key, children)
        .class("panel")
        .with_border_title(RichText {
            spans: vec![strong(format!(" {title} "), p.text)],
            ..RichText::default()
        })
}

/// `width` cells of a meter filled `part` of `whole`: `████░░░░`.
pub fn meter(part: u64, whole: u64, width: usize) -> (String, String) {
    let filled = if whole == 0 {
        0
    } else {
        let ratio = (u128::from(part.min(whole)) * width as u128) / u128::from(whole);
        usize::try_from(ratio).unwrap_or(width)
    };
    ("█".repeat(filled), "░".repeat(width - filled))
}

/// The grey bars a tile shows while it loads.
pub fn skeleton(key: u64, rows: usize, p: &Palette) -> Vec<Node> {
    (0..rows)
        .map(|row| {
            let width = [22, 30, 16, 26][row % 4];
            line(key + row as u64, vec![span("▁".repeat(width), p.border)])
        })
        .collect()
}

/// `1.2 MiB/s`.
pub fn rate(bytes_per_second: u64) -> String {
    format!("{}/s", crate::screens::search::human_size(bytes_per_second))
}

/// `42 s`, `3 min`, `2 h`.
pub fn age(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        _ => format!("{} h", seconds / 3600),
    }
}

/// `18,204`.
pub fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meters_fill_in_proportion_and_never_overflow() {
        assert_eq!(meter(1, 4, 8), ("██".into(), "░░░░░░".into()));
        assert_eq!(meter(9, 4, 4), ("████".into(), String::new()));
        assert_eq!(meter(1, 0, 3), (String::new(), "░░░".into()));
    }

    #[test]
    fn numbers_read_well() {
        assert_eq!(count(18_204), "18,204");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_000_000), "1,000,000");
        assert_eq!(age(42), "42 s");
        assert_eq!(age(95), "1 min");
        assert_eq!(age(7_300), "2 h");
    }
}
