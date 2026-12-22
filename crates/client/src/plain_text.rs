//! Untrusted text, such as what a model wrote about a file, made safe to print: terminal escape
//! sequences removed whole, and with them every control, bidirectional and invisible character.
//!
//! The server removes the same characters before it stores an answer (the domain's
//! `model_answer`), and keeps what is left of a sequence, such as `[31m`. A client does not rely
//! on either.

use std::fmt::Write as _;
use std::iter::Peekable;
use std::str::Chars;

const ESC: char = '\u{1B}';
const BEL: char = '\u{07}';
/// String Terminator, as one character.
const ST: char = '\u{9C}';

/// `text` on one line: every run of white space is one space, sequences and hidden characters
/// are gone.
pub fn one_line(text: &str) -> String {
    let visible: String = without_sequences(text)
        .chars()
        .filter(|&c| c.is_whitespace() || !is_hidden(c))
        .collect();
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` with `\n` line ends and tabs, without sequences and other hidden characters.
pub fn lines(text: &str) -> String {
    let unix = without_sequences(text).replace("\r\n", "\n");
    let kept: String = unix
        .chars()
        .filter_map(|c| match c {
            '\n' | '\t' => Some(c),
            '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}' => Some('\n'),
            c if is_hidden(c) => None,
            c => Some(c),
        })
        .collect();
    kept.trim().to_owned()
}

/// `json`, a JSON document, with the hidden characters that JSON allows in a string written as
/// `\uXXXX`: DEL, the C1 controls, bidirectional and invisible characters. The document says the
/// same, and printing it does nothing to a terminal.
pub fn escape_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        // Below DEL only the document's own line breaks are left: JSON escapes the others.
        if c < '\u{7F}' || !is_hidden(c) {
            out.push(c);
            continue;
        }
        for unit in c.encode_utf16(&mut [0; 2]) {
            let _ = write!(out, "\\u{unit:04x}");
        }
    }
    out
}

/// Characters a reader cannot see, or that change the order in which others are shown: the list
/// of the domain's `model_answer`. The zero-width joiner and non-joiner stay: emoji and several
/// scripts need them.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{061C}'
            | '\u{200B}'
            | '\u{200E}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}')
}

/// `text` without ECMA-48 escape sequences, in their 7-bit (`ESC [`) and 8-bit (U+009B) forms.
fn without_sequences(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ESC => skip_escape(&mut chars),
            '\u{9B}' => skip_control_sequence(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9D}'..='\u{9F}' => skip_string(&mut chars),
            c => out.push(c),
        }
    }
    out
}

/// Skips what follows an ESC: a control sequence, a string, or a short escape such as `(B`.
fn skip_escape(chars: &mut Peekable<Chars<'_>>) {
    match chars.peek() {
        Some('[') => {
            chars.next();
            skip_control_sequence(chars);
        }
        Some(']' | 'P' | 'X' | '^' | '_') => {
            chars.next();
            skip_string(chars);
        }
        _ => {
            while chars.next_if(|c| matches!(c, ' '..='/')).is_some() {}
            chars.next_if(|c| matches!(c, '0'..='~'));
        }
    }
}

/// Skips a control sequence's parameters and its final character.
fn skip_control_sequence(chars: &mut Peekable<Chars<'_>>) {
    while chars.next_if(|c| matches!(c, ' '..='?')).is_some() {}
    chars.next_if(|c| matches!(c, '@'..='~'));
}

/// Skips a string sequence (a title, a link, a clipboard write) to its terminator. One that is
/// not terminated ends with its line, so it never takes the rest of the text with it.
fn skip_string(chars: &mut Peekable<Chars<'_>>) {
    while chars
        .next_if(|c| !matches!(*c, BEL | ST | ESC | '\n'))
        .is_some()
    {}
    // An ESC stays for the caller: with `\` it is the terminator, a short escape of its own.
    chars.next_if(|c| matches!(*c, BEL | ST));
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::Transcript;

    use super::*;

    #[test]
    fn whole_sequences_are_removed() {
        let cases = [
            ("\u{1b}[31mred\u{1b}[0m", "red"),
            ("\u{1b}[2J\u{1b}[1;1Hhome", "home"),
            ("\u{9b}31mred", "red"),
            ("\u{1b}]0;owned\u{7}title", "title"),
            (
                "\u{1b}]8;;https://evil.example\u{1b}\\link\u{1b}]8;;\u{1b}\\",
                "link",
            ),
            ("\u{1b}]52;c;cm0gLXJm\u{9c}copied", "copied"),
            ("\u{9d}0;owned\u{9c}title", "title"),
            ("\u{1b}Pq#0\u{1b}\\sixel", "sixel"),
            ("\u{1b}(0charset\u{1b}c reset", "charset reset"),
            ("\u{1b}\u{1b}[31mtwice", "twice"),
            ("cut\u{1b}", "cut"),
            ("cut\u{1b}[31", "cut"),
        ];
        for (text, clean) in cases {
            assert_eq!(one_line(text), clean, "{text:?}");
            assert_eq!(lines(text), clean, "{text:?}");
        }
    }

    #[test]
    fn an_unterminated_string_ends_with_its_line() {
        assert_eq!(lines("a\u{1b}]0;title\nb"), "a\nb");
        assert_eq!(one_line("a\u{1b}]0;title\nb"), "a b");
    }

    #[test]
    fn controls_and_reordering_characters_are_removed() {
        let text = "a\u{0}b\u{8}\u{7f}\u{85}c\u{202e}d\u{2066}e\u{200b}f\u{feff}\u{e0041}g";
        assert_eq!(one_line(text), "ab cdefg");
        assert_eq!(lines(text), "ab\ncdefg");
        assert_eq!(one_line("  a\r\n\tb  "), "a b");
        assert_eq!(lines("a\r\n\tb\rc"), "a\n\tb\nc");
    }

    #[test]
    fn ordinary_text_stays() {
        for text in ["Olá, 報告 👩\u{200d}🚀 [31m]", "a \\ b ] c"] {
            assert_eq!(one_line(text), text);
            assert_eq!(lines(text), text);
        }
    }

    /// The domain decides which characters are hidden; its list and this one stay the same.
    #[test]
    fn the_same_characters_are_hidden_as_on_the_server() {
        let points = (0..=0x2100).chain(0xFE00..=0xFFFF).chain(0xE0000..=0xE0100);
        for c in points.filter_map(char::from_u32) {
            // These start a sequence here; the server removes only the character.
            if matches!(
                c,
                ESC | '\u{90}' | '\u{98}' | '\u{9B}' | '\u{9D}'..='\u{9F}'
            ) {
                continue;
            }
            let text = format!("a{c}b");
            let server = Transcript::check(&text).unwrap().into_string();
            assert_eq!(lines(&text), server, "{:x}", u32::from(c));
        }
    }

    #[test]
    fn escaped_json_says_the_same_without_hidden_characters() {
        let value = serde_json::json!({
            "a": "\u{1b}[31m\u{7f}\u{9b}2J\u{202e}x\u{e0041}\n\u{200d}é",
        });
        for json in [
            serde_json::to_string_pretty(&value).unwrap(),
            value.to_string(),
        ] {
            let escaped = escape_json(&json);
            assert!(
                !escaped.chars().any(|c| c != '\n' && is_hidden(c)),
                "{escaped:?}"
            );
            let back: serde_json::Value = serde_json::from_str(&escaped).unwrap();
            assert_eq!(back, value);
        }
    }
}
