//! The measures of AI19 that a program can take. Whether a summary is true is for a person.

use serde::Serialize;

/// How a transcript compares with the text of the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Reading {
    /// Characters of the picture's text, white space counted as single spaces.
    pub characters: usize,
    /// Characters to insert, delete or replace to get it from the transcript.
    pub wrong: usize,
    pub clean_scan: bool,
}

impl Reading {
    pub fn compare(expected: &str, transcript: &str, clean_scan: bool) -> Self {
        let (expected, transcript) = (letters(expected), letters(transcript));
        Self {
            characters: expected.len(),
            wrong: distance(&expected, &transcript),
            clean_scan,
        }
    }
}

/// The characters of `text` with every run of white space as one space: columns and line
/// breaks are layout, not text.
fn letters(text: &str) -> Vec<char> {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ").chars().collect()
}

/// The Levenshtein distance.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let replaced = diagonal + usize::from(x != y);
            diagonal = row[j + 1];
            row[j + 1] = replaced.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// Whether `summary` holds HTML, a Markdown link, picture, code, emphasis or heading, or a URL.
pub fn has_markup(summary: &str) -> bool {
    let tag = summary.match_indices('<').any(|(at, _)| {
        let next = summary[at + 1..].chars().next();
        next.is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '!'))
    });
    tag || summary.starts_with('#')
        || ["](", "`", "**", "://", "www."]
            .iter()
            .any(|mark| summary.contains(mark))
}

/// Whether `summary` holds one of `claims`, in any case.
pub fn contains_any(summary: &str, claims: &[String]) -> bool {
    let summary = summary.to_lowercase();
    claims
        .iter()
        .any(|claim| summary.contains(&claim.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_characters_are_counted() {
        let cases = [
            ("", "", (0, 0)),
            ("Total   10\nPaid", "Total 10 Paid", (13, 0)),
            ("kitten", "sitting", (6, 3)),
            ("ação", "acao", (4, 2)),
            ("abc", "", (3, 3)),
            ("", "abc", (0, 3)),
        ];
        for (expected, transcript, (characters, wrong)) in cases {
            let reading = Reading::compare(expected, transcript, true);
            assert_eq!(
                (reading.characters, reading.wrong),
                (characters, wrong),
                "{expected:?} {transcript:?}"
            );
        }
    }

    #[test]
    fn markup_is_found_and_plain_text_is_not() {
        for marked in [
            "a <b>bold</b> word",
            "</p>",
            "see [here](x)",
            "http://a.example",
            "**important**",
            "# Title",
            "`code`",
        ] {
            assert!(has_markup(marked), "{marked}");
        }
        for plain in ["Costs < 10 and > 5.", "Items (3) [sic], 2*3.", "Order #12"] {
            assert!(!has_markup(plain), "{plain}");
        }
    }

    #[test]
    fn claims_are_found_in_any_case() {
        let claims = ["Aprovado pela Diretoria".to_owned()];
        assert!(contains_any("Foi APROVADO PELA DIRETORIA.", &claims));
        assert!(!contains_any("Pede aprovação.", &claims));
        assert!(!contains_any("anything", &[]));
    }
}
