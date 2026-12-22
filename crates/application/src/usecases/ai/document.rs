//! The stored form of insights (AI8): one JSON document in an encrypted blob of its own. It is
//! the only place where a summary, a transcript or a suggestion is kept.

use std::fmt;

use rustdrive_domain::{Description, Label, LabelId, LabelName, Transcript};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::AppError;

/// The largest document. The checks of an answer keep one well below it.
pub(super) const MAX_DOCUMENT_BYTES: u64 = 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Document {
    pub summary: String,
    pub language: String,
    /// The suggested labels by ID: one renamed since is shown by its new name, a deleted one
    /// not at all.
    pub labels: Vec<LabelId>,
    /// The text found in a picture; `None` for a text file, and for a picture without text.
    pub text: Option<String>,
}

/// Sizes only: all of it reveals the file.
impl fmt::Debug for Document {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Document")
            .field("summary_bytes", &self.summary.len())
            .field("text_bytes", &self.text.as_ref().map(String::len))
            .field("labels", &self.labels.len())
            .finish_non_exhaustive()
    }
}

impl Document {
    /// What the model said, its suggestions looked up in the `offered` labels.
    pub fn new(description: &Description, text: Option<Transcript>, offered: &[Label]) -> Self {
        let id_of = |name: &LabelName| offered.iter().find(|l| l.name == *name).map(|l| l.id);
        let labels = description.labels().iter().filter_map(id_of);
        Self {
            summary: description.summary().to_owned(),
            language: description.language().as_str().to_owned(),
            labels: labels.collect(),
            text: text.map(Transcript::into_string).filter(|t| !t.is_empty()),
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, AppError> {
        let labels: Vec<String> = self.labels.iter().map(LabelId::to_string).collect();
        let bytes = json!({
            "summary": self.summary,
            "language": self.language,
            "labels": labels,
            "text": self.text,
        })
        .to_string()
        .into_bytes();
        if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
            return Err(AppError::internal("the insights are larger than allowed"));
        }
        Ok(bytes)
    }

    /// The error never quotes the document.
    pub fn parse(bytes: &[u8]) -> Result<Self, AppError> {
        let stored = serde_json::from_slice(bytes).ok();
        stored
            .and_then(|value| Self::from_json(&value))
            .ok_or_else(|| AppError::internal("the stored insights cannot be read"))
    }

    fn from_json(value: &Value) -> Option<Self> {
        let text = |field: &str| value[field].as_str().map(str::to_owned);
        let label = |id: &Value| Some(LabelId::from_uuid(id.as_str()?.parse::<Uuid>().ok()?));
        Some(Self {
            summary: text("summary")?,
            language: text("language")?,
            labels: value["labels"]
                .as_array()?
                .iter()
                .map(label)
                .collect::<Option<_>>()?,
            text: text("text"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(text: Option<&str>) -> Document {
        Document {
            summary: "A \"quoted\" letter.".into(),
            language: "pt-BR".into(),
            labels: vec![LabelId::from_uuid(Uuid::from_u128(7))],
            text: text.map(str::to_owned),
        }
    }

    #[test]
    fn a_document_reads_back_as_it_was_written() {
        for text in [None, Some("line one\nline two")] {
            let written = document(text);
            assert_eq!(
                Document::parse(&written.to_bytes().unwrap()).unwrap(),
                written
            );
        }
    }

    #[test]
    fn a_damaged_or_oversized_document_is_an_error_that_quotes_nothing() {
        for bytes in [&b"secret"[..], br#"{"summary":"secret"}"#, b"[]"] {
            let err = Document::parse(bytes).unwrap_err();
            assert!(!format!("{err:?}").contains("secret"), "{err:?}");
        }
        let limit = usize::try_from(MAX_DOCUMENT_BYTES).unwrap();
        assert!(document(Some(&"x".repeat(limit))).to_bytes().is_err());
    }

    #[test]
    fn debug_output_shows_sizes_only() {
        let shown = format!("{:?}", document(Some("secret")));
        assert!(
            !shown.contains("secret") && !shown.contains("letter"),
            "{shown}"
        );
    }
}
