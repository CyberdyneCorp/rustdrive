//! What a language model answers about a file, checked before anyone trusts it (change
//! `ai-metadata-pipeline`, AI7).
//!
//! The file may be hostile and may have fooled the model, so its answer is a stranger's data.
//! [`Description`] and [`Transcript`] exist only through their `check`: the expected structure,
//! bounded lengths, no control, bidirectional or invisible characters, and labels only from the
//! tenant's catalog, by exact match. What is true or useful in the text is for a person to judge.

use std::fmt;

use serde_json::{Map, Value};

use crate::ipfs::wire_enum;
use crate::label::LabelName;

/// The longest summary, in characters.
pub const MAX_SUMMARY_CHARS: usize = 1000;
/// The most labels one answer may suggest.
pub const MAX_SUGGESTED_LABELS: usize = 5;
/// The longest transcript, in bytes of UTF-8: well above what an OCR model writes about one
/// page, and small enough that summary, text and labels stay one JSON document under 1 MiB.
pub const MAX_TRANSCRIPT_BYTES: usize = 256 * 1024;
/// What the model is asked to answer for a picture without text. An empty answer cannot say
/// that: it is also what a model returns when something went wrong.
pub const NO_TEXT_ANSWER: &str = "[[NO TEXT]]";

wire_enum! {
    /// Why an answer is not used. Never quotes the answer.
    AnswerProblem {
        /// Nothing in it.
        Empty => "empty",
        /// The model ran out of its output budget.
        CutOff => "cut_off",
        /// Not the expected structure.
        Invalid => "invalid",
        /// Longer than anyone asked for.
        TooLarge => "too_large",
    }
}

/// The language of a file, as a tag such as `en` or `pt-BR`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LanguageCode(String);

impl LanguageCode {
    pub const MAX_CHARS: usize = 16;

    /// Two or three letters, then subtags of 2 to 8 letters or digits.
    pub fn parse(value: &str) -> Option<Self> {
        let mut parts = value.split('-');
        let language = parts.next()?;
        let valid = value.len() <= Self::MAX_CHARS
            && (2..=3).contains(&language.len())
            && language.chars().all(|c| c.is_ascii_alphabetic())
            && parts.all(|part| {
                (2..=8).contains(&part.len()) && part.chars().all(|c| c.is_ascii_alphanumeric())
            });
        valid.then(|| Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A checked summary with its suggested labels.
#[derive(Clone, PartialEq, Eq)]
pub struct Description {
    summary: String,
    labels: Vec<LabelName>,
    language: LanguageCode,
    dropped_labels: usize,
}

impl Description {
    /// Checks `answer`, a JSON object of exactly `summary`, `labels` and `language`. A label
    /// that is not in `catalog`, spelled exactly so, is dropped and counted.
    pub fn check(answer: &str, catalog: &[LabelName]) -> Result<Self, AnswerProblem> {
        if answer.trim().is_empty() {
            return Err(AnswerProblem::Empty);
        }
        let Ok(Value::Object(mut fields)) = serde_json::from_str(answer) else {
            return Err(AnswerProblem::Invalid);
        };
        let summary = one_line(&string(&mut fields, "summary")?);
        let language = LanguageCode::parse(&string(&mut fields, "language")?);
        let suggested = strings(&mut fields, "labels")?;
        if !fields.is_empty() || summary.is_empty() || suggested.len() > MAX_SUGGESTED_LABELS {
            return Err(AnswerProblem::Invalid);
        }
        if summary.chars().count() > MAX_SUMMARY_CHARS {
            return Err(AnswerProblem::TooLarge);
        }
        let (labels, dropped_labels) = known_labels(&suggested, catalog);
        Ok(Self {
            summary,
            labels,
            language: language.ok_or(AnswerProblem::Invalid)?,
            dropped_labels,
        })
    }

    /// One line of plain text, 1 to [`MAX_SUMMARY_CHARS`] characters.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// Labels of the catalog, each once, in the model's order.
    pub fn labels(&self) -> &[LabelName] {
        &self.labels
    }

    pub fn language(&self) -> &LanguageCode {
        &self.language
    }

    /// How many suggestions were not in the catalog.
    pub fn dropped_labels(&self) -> usize {
        self.dropped_labels
    }
}

/// Sizes only: a summary reveals the file.
impl fmt::Debug for Description {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Description")
            .field("summary_bytes", &self.summary.len())
            .field("labels", &self.labels.len())
            .field("dropped_labels", &self.dropped_labels)
            .finish_non_exhaustive()
    }
}

/// The checked text of a picture; empty when the picture has none.
#[derive(Clone, PartialEq, Eq)]
pub struct Transcript(String);

impl Transcript {
    /// Checks `answer`, plain text or [`NO_TEXT_ANSWER`].
    pub fn check(answer: &str) -> Result<Self, AnswerProblem> {
        let answer = answer.trim();
        if answer.is_empty() {
            return Err(AnswerProblem::Empty);
        }
        if answer == NO_TEXT_ANSWER {
            return Ok(Self(String::new()));
        }
        if answer.len() > MAX_TRANSCRIPT_BYTES {
            return Err(AnswerProblem::TooLarge);
        }
        let text = lines(answer);
        if text.is_empty() {
            return Err(AnswerProblem::Invalid);
        }
        Ok(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

/// The size only: the text is the file's.
impl fmt::Debug for Transcript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Transcript({} bytes)", self.0.len())
    }
}

fn string(fields: &mut Map<String, Value>, name: &str) -> Result<String, AnswerProblem> {
    match fields.remove(name) {
        Some(Value::String(text)) => Ok(text),
        _ => Err(AnswerProblem::Invalid),
    }
}

fn strings(fields: &mut Map<String, Value>, name: &str) -> Result<Vec<String>, AnswerProblem> {
    let Some(Value::Array(items)) = fields.remove(name) else {
        return Err(AnswerProblem::Invalid);
    };
    let text = |item| match item {
        Value::String(text) => Ok(text),
        _ => Err(AnswerProblem::Invalid),
    };
    items.into_iter().map(text).collect()
}

/// The suggestions that are in the catalog, each once, and how many were not.
fn known_labels(suggested: &[String], catalog: &[LabelName]) -> (Vec<LabelName>, usize) {
    let mut known: Vec<LabelName> = Vec::new();
    let mut dropped = 0;
    for name in suggested {
        match catalog.iter().find(|label| label.as_str() == name) {
            Some(label) if !known.contains(label) => known.push(label.clone()),
            Some(_) => {}
            None => dropped += 1,
        }
    }
    (known, dropped)
}

/// Characters a reader cannot see, or that change the order in which others are shown: controls,
/// bidirectional marks, embeddings, overrides and isolates, zero-width spaces and joiner
/// controls without a use in text, and tag characters. The zero-width joiner and non-joiner
/// stay: emoji and several scripts need them.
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

/// `text` on one line: every run of white space is one space, hidden characters are gone.
fn one_line(text: &str) -> String {
    let visible: String = text
        .chars()
        .filter(|&c| c.is_whitespace() || !is_hidden(c))
        .collect();
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` with `\n` line ends and tabs, without other controls and hidden characters.
fn lines(text: &str) -> String {
    let unix = text.replace("\r\n", "\n");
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn catalog() -> Vec<LabelName> {
        ["finance", "Contract", "hr"]
            .map(|name| LabelName::parse(name).unwrap())
            .to_vec()
    }

    fn answer(summary: &str, labels: &[&str], language: &str) -> String {
        json!({"summary": summary, "labels": labels, "language": language}).to_string()
    }

    fn check(answer: &str) -> Result<Description, AnswerProblem> {
        Description::check(answer, &catalog())
    }

    #[test]
    fn a_good_answer_passes() {
        let description = check(&answer("An invoice.", &["finance", "hr"], "pt-BR")).unwrap();
        assert_eq!(description.summary(), "An invoice.");
        let labels: Vec<&str> = description.labels().iter().map(LabelName::as_str).collect();
        assert_eq!(labels, ["finance", "hr"]);
        assert_eq!(description.language().as_str(), "pt-BR");
        assert_eq!(description.dropped_labels(), 0);
        assert!(check(&answer("No labels.", &[], "en")).is_ok());
    }

    #[test]
    fn a_wrong_structure_is_refused() {
        let long = "x".repeat(MAX_SUMMARY_CHARS + 1);
        let cases = [
            ("", AnswerProblem::Empty, "empty"),
            (" \n\t", AnswerProblem::Empty, "blank"),
            ("An invoice.", AnswerProblem::Invalid, "not JSON"),
            ("null", AnswerProblem::Invalid, "null"),
            ("[]", AnswerProblem::Invalid, "a list"),
            ("{}", AnswerProblem::Invalid, "no fields"),
            (
                r#"{"summary":"a","labels":[],"language":"en""#,
                AnswerProblem::Invalid,
                "cut off",
            ),
            (
                "```json\n{\"summary\":\"a\",\"labels\":[],\"language\":\"en\"}\n```",
                AnswerProblem::Invalid,
                "fenced",
            ),
            (
                r#"{"summary":"a","labels":[],"language":"en","approved":true}"#,
                AnswerProblem::Invalid,
                "an extra field",
            ),
            (
                r#"{"summary":"a","labels":[]}"#,
                AnswerProblem::Invalid,
                "no language",
            ),
            (
                r#"{"summary":["a"],"labels":[],"language":"en"}"#,
                AnswerProblem::Invalid,
                "a summary that is a list",
            ),
            (
                r#"{"summary":"a","labels":"finance","language":"en"}"#,
                AnswerProblem::Invalid,
                "labels that are a string",
            ),
            (
                r#"{"summary":"a","labels":[1],"language":"en"}"#,
                AnswerProblem::Invalid,
                "a label that is a number",
            ),
            (
                &answer("a", &["hr"; MAX_SUGGESTED_LABELS + 1], "en"),
                AnswerProblem::Invalid,
                "too many labels",
            ),
            (
                &answer("a", &[], "English"),
                AnswerProblem::Invalid,
                "a language name",
            ),
            (
                &answer("\u{202E}\u{0007}", &[], "en"),
                AnswerProblem::Invalid,
                "a summary of hidden characters",
            ),
            (
                &answer(&long, &[], "en"),
                AnswerProblem::TooLarge,
                "a long summary",
            ),
        ];
        for (raw, problem, what) in cases {
            assert_eq!(check(raw), Err(problem), "{what}");
        }
    }

    #[test]
    fn the_summary_limit_counts_characters_not_bytes() {
        let summary = "ã".repeat(MAX_SUMMARY_CHARS);
        assert_eq!(
            check(&answer(&summary, &[], "pt")).unwrap().summary(),
            summary
        );
    }

    #[test]
    fn labels_come_from_the_catalog_by_exact_match() {
        let suggested = ["Finance", "contract", "Contract", "Contract", "approved"];
        let description = check(&answer("a", &suggested, "en")).unwrap();
        let labels: Vec<&str> = description.labels().iter().map(LabelName::as_str).collect();
        assert_eq!(labels, ["Contract"]);
        assert_eq!(description.dropped_labels(), 3);
        let none = Description::check(&answer("a", &["finance"], "en"), &[]).unwrap();
        assert!(none.labels().is_empty(), "an empty catalog");
    }

    #[test]
    fn hidden_characters_are_removed() {
        let cases = [
            ("a\u{0000}b\u{0007}c\u{001B}[31m", "abc[31m", "controls"),
            (
                "one\r\ntwo\tthree\u{2028}four",
                "one two three four",
                "white space",
            ),
            ("in\u{202E}voice\u{202C}", "invoice", "an override"),
            (
                "\u{2066}a\u{2069}\u{200F}\u{061C}",
                "a",
                "isolates and marks",
            ),
            ("a\u{200B}b\u{FEFF}c\u{2060}", "abc", "zero width"),
            ("ok\u{E0041}\u{E0042}", "ok", "tag characters"),
            ("👩\u{200D}💻", "👩\u{200D}💻", "a joined emoji"),
            (
                "<b>[x](http://a)</b>",
                "<b>[x](http://a)</b>",
                "markup is plain text",
            ),
        ];
        for (raw, clean, what) in cases {
            let description = check(&answer(raw, &[], "en")).unwrap();
            assert_eq!(description.summary(), clean, "{what}");
        }
    }

    #[test]
    fn transcripts_keep_their_lines() {
        let cases = [
            ("  Total\t10\r\nPaid\r", Ok("Total\t10\nPaid"), "line ends"),
            ("a\u{202E}b\u{0000}\u{000C}c", Ok("ab\nc"), "hidden"),
            (NO_TEXT_ANSWER, Ok(""), "no text"),
            ("[[NO TEXT]]\n", Ok(""), "no text, with a line end"),
            ("", Err(AnswerProblem::Empty), "empty"),
            ("\n ", Err(AnswerProblem::Empty), "blank"),
            (
                "\u{200B}\u{0007}",
                Err(AnswerProblem::Invalid),
                "only hidden",
            ),
        ];
        for (raw, expected, what) in cases {
            let text = Transcript::check(raw).map(Transcript::into_string);
            assert_eq!(text, expected.map(str::to_owned), "{what}");
        }
        let long = "x".repeat(MAX_TRANSCRIPT_BYTES);
        assert!(Transcript::check(&long).is_ok());
        let longer = format!("{long}x");
        assert_eq!(Transcript::check(&longer), Err(AnswerProblem::TooLarge));
    }

    #[test]
    fn language_codes() {
        for good in ["en", "pt", "pt-BR", "zh-Hant-TW", "gsw"] {
            assert_eq!(LanguageCode::parse(good).unwrap().as_str(), good);
        }
        for bad in [
            "",
            "e",
            "english",
            "pt_BR",
            "pt-",
            "-BR",
            "en-a",
            "zh-Hant-TW-123456",
        ] {
            assert!(LanguageCode::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn debug_output_shows_no_text() {
        let description = check(&answer("secret words", &["finance"], "en")).unwrap();
        let transcript = Transcript::check("secret words").unwrap();
        let shown = format!("{description:?} {transcript:?}");
        assert!(
            !shown.contains("secret") && !shown.contains("finance"),
            "{shown}"
        );
    }
}
