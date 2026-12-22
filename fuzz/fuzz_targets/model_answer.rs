//! Any text a model may answer (AI pipeline AI7): the checks never panic, and what they accept
//! keeps its bounds, holds no control, bidirectional or other hidden character, names labels of
//! the catalog only, and is accepted unchanged when checked again.

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use rustdrive_domain::model_answer::{
    MAX_SUGGESTED_LABELS, MAX_SUMMARY_CHARS, MAX_TRANSCRIPT_BYTES,
};
use rustdrive_domain::{Description, LabelName, Transcript};
use serde_json::json;

static CATALOG: LazyLock<Vec<LabelName>> = LazyLock::new(|| {
    ["finance", "Contract", "hr"]
        .map(|name| LabelName::parse(name).expect("a label"))
        .to_vec()
});

/// Written apart from the domain's own list, so that a mistake there shows.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(u32::from(c), 0x61C | 0x200B | 0x200E | 0x200F | 0x202A..=0x202E
            | 0x2066..=0x2069 | 0xFEFF | 0xE0000..=0xE007F)
}

fn description(answer: &str) {
    let Ok(checked) = Description::check(answer, &CATALOG) else {
        return;
    };
    let (summary, labels) = (checked.summary(), checked.labels());
    assert!((1..=MAX_SUMMARY_CHARS).contains(&summary.chars().count()));
    assert!(!summary.chars().any(hidden), "{summary:?}");
    assert!(labels.len() + checked.dropped_labels() <= MAX_SUGGESTED_LABELS);
    for (at, label) in labels.iter().enumerate() {
        assert!(CATALOG.contains(label) && !labels[..at].contains(label));
    }
    let names: Vec<&str> = labels.iter().map(LabelName::as_str).collect();
    let language = checked.language().as_str();
    let again = json!({"summary": summary, "labels": names, "language": language}).to_string();
    let again = Description::check(&again, &CATALOG).expect("a checked answer is a good answer");
    assert_eq!(again.summary(), summary);
    assert_eq!(again.labels(), labels);
}

fn transcript(answer: &str) {
    let Ok(checked) = Transcript::check(answer) else {
        return;
    };
    let text = checked.as_str();
    assert!(text.len() <= MAX_TRANSCRIPT_BYTES);
    let odd = |c| hidden(c) && c != '\n' && c != '\t';
    assert!(!text.chars().any(odd), "{text:?}");
    // Hidden characters inside the no-text marker leave the marker, which reads as no text.
    if let Ok(again) = Transcript::check(text) {
        assert!(again.as_str() == text || again.as_str().is_empty());
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(answer) = std::str::from_utf8(data) else {
        return;
    };
    description(answer);
    transcript(answer);
});
