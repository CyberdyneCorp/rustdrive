//! The AI summary in the preview (change `ai-metadata-pipeline`, AI18), read-only: the preview
//! reads the insights a file has and never asks for any, so browsing sends no file anywhere.
//!
//! They are read once the rest of the preview is shown. While the server answers 202 the preview
//! says so and reads again after `Retry-After`, on the app's clock and only while it is open. No
//! insights, the feature off and a failed read (other than a lost session) show nothing.
//!
//! **A model wrote the summary after reading a file that may be hostile**: it goes through
//! [`plain_text`] before it is kept.

use std::time::Duration;

use rustdrive_client::plain_text;
use unicode_width::UnicodeWidthChar;

use crate::remote::{InsightsAnswer, RemoteError, RemoteResult, Summary};

/// Rows the summary takes at most, so metadata and annotations stay in view below it.
pub const SUMMARY_ROWS: usize = 6;

/// The shortest pause between two reads, whatever `Retry-After` says.
const MIN_PAUSE: Duration = Duration::from_secs(1);

const INDENT: &str = "  ";

/// What the preview knows of the file's insights.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum State {
    /// None, not known yet, or not to be had: nothing shows.
    #[default]
    Nothing,
    Pending {
        /// The model service does not answer: hours, not seconds.
        waiting: bool,
        next: Next,
    },
    /// The summary, safe to print.
    Ready(Summary),
}

/// When insights being made are read again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// This long after the clock's next tick.
    In(Duration),
    /// At this time of the clock.
    At(Duration),
    /// The read is under way.
    Asked,
}

impl State {
    /// Takes the server's answer. Only a lost session is an error; any other failure leaves
    /// the preview without a summary.
    pub fn answered(&mut self, answer: RemoteResult<InsightsAnswer>) -> RemoteResult<()> {
        *self = match answer {
            Ok(InsightsAnswer::Ready(summary)) => Self::Ready(Summary {
                text: plain_text::one_line(&summary.text),
                ..summary
            }),
            Ok(InsightsAnswer::Pending {
                waiting,
                retry_after,
            }) => Self::Pending {
                waiting,
                next: Next::In(retry_after.max(MIN_PAUSE)),
            },
            Err(RemoteError::Unauthenticated) => return Err(RemoteError::Unauthenticated),
            Ok(InsightsAnswer::None) | Err(_) => Self::Nothing,
        };
        Ok(())
    }

    /// The clock moved to `now`: whether to read the insights again.
    pub fn due(&mut self, now: Duration) -> bool {
        let Self::Pending { next, .. } = self else {
            return false;
        };
        match *next {
            Next::In(wait) => {
                *next = Next::At(now.saturating_add(wait));
                false
            }
            Next::At(at) if now >= at => {
                *next = Next::Asked;
                true
            }
            Next::At(_) | Next::Asked => false,
        }
    }

    /// The rows to show, in a page of `width` columns; none when there is nothing to say.
    pub fn rows(&self, width: u16) -> Vec<String> {
        match self {
            Self::Nothing => Vec::new(),
            Self::Pending { waiting: false, .. } => vec!["AI summary: being made...".into()],
            Self::Pending { waiting: true, .. } => {
                vec!["AI summary: waiting for the AI service, which can take hours.".into()]
            }
            Self::Ready(summary) => {
                let mut rows = vec![heading(summary)];
                let room = usize::from(width).saturating_sub(INDENT.len()).max(1);
                let lines = wrap(&summary.text, room, SUMMARY_ROWS);
                rows.extend(lines.iter().map(|line| format!("{INDENT}{line}")));
                rows
            }
        }
    }
}

fn heading(summary: &Summary) -> String {
    let mut heading = "Summary written by AI, can be wrong".to_owned();
    if summary.truncated {
        heading.push_str("; of the beginning of the file only");
    }
    if summary.outdated {
        heading.push_str("; by an earlier version");
    }
    heading
}

/// `text` in at most `rows` lines of at most `width` columns, broken between words, or inside
/// one that is longer than a line. Text that does not fit ends in `…`.
fn wrap(text: &str, width: usize, rows: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let end = line_end(rest, width);
        if lines.len() + 1 == rows && end < rest.len() {
            let end = line_end(rest, width.saturating_sub(1));
            lines.push(format!("{}…", rest[..end].trim_end()));
            break;
        }
        lines.push(rest[..end].trim_end().to_owned());
        rest = rest[end..].trim_start();
    }
    lines
}

/// Where the first line of `text` ends: after the last word that fits in `width` columns, or
/// inside the first word when that one does not fit. At least one character.
fn line_end(text: &str, width: usize) -> usize {
    let mut used = 0;
    let mut space = None;
    for (at, c) in text.char_indices() {
        if c == ' ' {
            space = Some(at);
        }
        used += c.width().unwrap_or(0);
        if used > width {
            let first = c.len_utf8();
            return space.unwrap_or(if at == 0 { first } else { at });
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(text: &str) -> Summary {
        Summary {
            text: text.into(),
            truncated: false,
            outdated: false,
        }
    }

    fn pending(secs: u64) -> InsightsAnswer {
        InsightsAnswer::Pending {
            waiting: false,
            retry_after: Duration::from_secs(secs),
        }
    }

    #[test]
    fn it_is_read_again_once_after_retry_after() {
        let at = Duration::from_secs;
        let mut state = State::default();
        assert!(!state.due(at(1)), "nothing to wait for");
        state.answered(Ok(pending(5))).unwrap();
        assert!(!state.due(at(10)), "the wait starts");
        assert!(!state.due(at(14)));
        assert!(state.due(at(15)));
        assert!(!state.due(at(99)), "one read at a time");
        state.answered(Ok(pending(0))).unwrap();
        assert!(!state.due(at(100)));
        assert!(!state.due(Duration::from_millis(100_900)), "never at once");
        assert!(state.due(at(101)));
        state
            .answered(Ok(InsightsAnswer::Ready(summary("Done."))))
            .unwrap();
        assert!(!state.due(at(999)));
    }

    #[test]
    fn only_a_lost_session_is_an_error() {
        for answer in [
            Ok(InsightsAnswer::None),
            Err(RemoteError::NotFound),
            Err(RemoteError::Unavailable { retry_after: None }),
        ] {
            let mut state = State::default();
            state.answered(Ok(pending(1))).unwrap();
            assert_eq!(state.answered(answer), Ok(()));
            assert_eq!(state, State::Nothing);
            assert_eq!(state.rows(80).len(), 0);
        }
        let lost = State::default().answered(Err(RemoteError::Unauthenticated));
        assert_eq!(lost, Err(RemoteError::Unauthenticated));
    }

    #[test]
    fn the_heading_says_who_wrote_it_and_of_what() {
        let state = State::Ready(Summary {
            truncated: true,
            outdated: true,
            ..summary("An invoice.")
        });
        assert_eq!(
            state.rows(80),
            [
                "Summary written by AI, can be wrong; of the beginning of the file only; by an \
                 earlier version",
                "  An invoice.",
            ]
        );
    }

    #[test]
    fn text_wraps_between_words_and_ends_in_an_ellipsis() {
        assert_eq!(wrap("one two three", 7, 9), ["one two", "three"]);
        assert_eq!(wrap("abcdefgh ij", 3, 9), ["abc", "def", "gh", "ij"]);
        assert_eq!(wrap("one two three four", 7, 2), ["one two", "three…"]);
        assert_eq!(wrap("one two", 7, 1), ["one two"]);
        assert_eq!(wrap("報告書です", 4, 9), ["報告", "書で", "す"]);
        assert_eq!(wrap("報告", 1, 9), ["報", "告"], "always moves on");
        assert_eq!(wrap("", 7, 2).len(), 0);
    }
}
