//! Styled words: what the printers hand to [`render`](super::render), and the shared
//! vocabulary of tones, status words and sizes.

/// What a piece of text means, and so how it looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    /// Bold: names and summaries.
    Strong,
    /// Dim: IDs, timestamps and other secondary columns.
    Muted,
    /// The keys of a panel.
    Key,
    /// Folders, in bold blue.
    Folder,
    /// URLs.
    Link,
    /// Green: ok, granted, verified, active.
    Good,
    /// Yellow: expiring, pending, planned.
    Warn,
    /// Red: revoked, expired, failed, errors.
    Bad,
    /// Green, not bold: JSON strings.
    Literal,
    /// Yellow, not bold: JSON numbers and booleans.
    Number,
}

/// A run of text in one tone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub tone: Tone,
}

impl Span {
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(text, Tone::Plain)
    }

    pub fn muted(text: impl Into<String>) -> Self {
        Self::new(text, Tone::Muted)
    }

    /// A status word in the color of what it says ([`status_tone`]).
    pub fn status(word: impl Into<String>) -> Self {
        let word = word.into();
        let tone = status_tone(&word);
        Self::new(word, tone)
    }
}

/// One printed line, or one table row (a span per column).
pub type Line = Vec<Span>;

/// The tone of a status word: green for success, yellow for what needs attention soon, red
/// for what is gone or failed; anything else bold.
pub fn status_tone(word: &str) -> Tone {
    const GOOD: [&str; 9] = [
        "ok",
        "granted",
        "verified",
        "active",
        "open",
        "done",
        "upload",
        "signed-in",
        "created",
    ];
    const WARN: [&str; 6] = [
        "expiring",
        "pending",
        "planned",
        "update",
        "trashed",
        "inherited",
    ];
    const BAD: [&str; 8] = [
        "revoked", "expired", "failed", "closed", "deleted", "removed", "trash", "error:",
    ];
    let word = word.to_ascii_lowercase();
    let word = word.as_str();
    if GOOD.contains(&word) {
        Tone::Good
    } else if WARN.contains(&word) {
        Tone::Warn
    } else if BAD.contains(&word) {
        Tone::Bad
    } else {
        Tone::Strong
    }
}

/// A byte count for people: `512 B`, `1.2 KiB`, `3.0 GiB`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    // Display only: the precision lost above 2^53 bytes does not show in one decimal.
    #[expect(clippy::cast_precision_loss, reason = "one decimal is shown")]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_binary_units_with_one_decimal() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KiB");
        assert_eq!(human_size(1234), "1.2 KiB");
        assert_eq!(human_size(5 * 1024 * 1024 * 1024), "5.0 GiB");
        assert_eq!(human_size(u64::MAX), "16.0 EiB");
    }

    #[test]
    fn status_words_take_the_color_of_what_they_say() {
        assert_eq!(status_tone("granted"), Tone::Good);
        assert_eq!(status_tone("Verified"), Tone::Good);
        assert_eq!(status_tone("expiring"), Tone::Warn);
        assert_eq!(status_tone("revoked"), Tone::Bad);
        assert_eq!(status_tone("FAILED"), Tone::Bad);
        assert_eq!(status_tone("viewer"), Tone::Strong);
    }
}
