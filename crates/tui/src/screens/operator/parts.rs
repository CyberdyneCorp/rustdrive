//! View pieces every operator screen shares: the status line with the answer's age and the
//! stale badge (K18), the cells of shards that did not answer, table cells and rows, and the
//! step track of a move. Pure functions of their arguments.

use std::ops::Range;

use termite::{Node, TextSpan};
use time::OffsetDateTime;
use time::macros::format_description;

use super::live::Live;
use crate::remote::RemoteError;
use crate::remote::operator::types::{ABORTED, Move, ShardFailed};
use crate::theme::{Palette, Rgb};
use crate::ui::{line, on, span, strong};

/// Where a screen draws: the theme's colors and the page's size in cells.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub p: &'a Palette,
    pub width: u16,
    /// Rows the page has below the console's chrome.
    pub height: u16,
}

impl Frame<'_> {
    /// Room for the wide layouts: two panels side by side, every table column.
    pub fn wide(&self) -> bool {
        self.width >= 100
    }
}

/// `09:30:00 UTC`.
pub fn clock(at: OffsetDateTime) -> String {
    let time = at.format(format_description!("[hour]:[minute]:[second]"));
    format!("{} UTC", time.unwrap_or_default())
}

/// `2026-06-01 09:30`.
pub fn date_time(at: OffsetDateTime) -> String {
    crate::screens::search::timestamp(at)
}

/// `4 min`, from the whole seconds between `from` and `to` (0 when `to` is earlier).
pub fn between(from: OffsetDateTime, to: OffsetDateTime) -> String {
    let seconds = (to - from).whole_seconds().max(0);
    crate::ui::age(u64::try_from(seconds).unwrap_or(0))
}

/// `12.3 GiB`.
pub fn size(bytes: u64) -> String {
    crate::screens::search::human_size(bytes)
}

/// `text` cut to `width` characters with an ellipsis, then padded to it.
pub fn cell(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return format!("{text:<width$}");
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `text` right-aligned in `width` characters.
pub fn right(text: &str, width: usize) -> String {
    format!("{text:>width$}")
}

/// An error in a few words.
pub fn short_error(error: &RemoteError) -> String {
    match error {
        RemoteError::Unavailable { .. } => "service unavailable".into(),
        RemoteError::RateLimited { .. } => "rate limited".into(),
        RemoteError::Unreachable { .. } => "server unreachable".into(),
        RemoteError::Forbidden { .. } => "permission denied".into(),
        RemoteError::NotFound => "not found".into(),
        other => other.to_string(),
    }
}

/// The first line of every screen: its title, when the shown answer was generated, and, when
/// the last refresh failed, why, with a `STALE` badge if the earlier answer is still shown.
pub fn status<T>(
    key: u64,
    title: &str,
    live: &Live<T>,
    generated_at: impl Fn(&T) -> OffsetDateTime,
    f: &Frame<'_>,
) -> Node {
    let p = f.p;
    let mut spans = vec![strong(title, p.text)];
    match &live.data {
        Some(data) => spans.push(span(
            format!(" · as of {}", clock(generated_at(data))),
            p.muted,
        )),
        None if live.error.is_none() => spans.push(span(" · loading…", p.muted)),
        None => {}
    }
    if let Some(error) = &live.error {
        let next = if live.poller.stopped() {
            "Ctrl+r retries"
        } else {
            "retrying"
        };
        spans.push(span("  ", p.muted));
        if live.stale() {
            spans.push(on(" STALE ", p.on_accent, p.warning));
            spans.push(span(" ", p.muted));
        }
        spans.push(span(
            format!("! {} · {next}", short_error(error)),
            p.warning,
        ));
    }
    line(key, spans)
}

/// The line saying which shards did not answer and that their figures are left out.
pub fn failed_line(key: u64, failed: &[ShardFailed], f: &Frame<'_>) -> Option<Node> {
    if failed.is_empty() {
        return None;
    }
    let p = f.p;
    let mut spans = vec![span("◌ partial: ", p.warning)];
    for (index, shard) in failed.iter().enumerate() {
        if index > 0 {
            spans.push(span(", ", p.muted));
        }
        spans.push(strong(shard.shard.as_str(), p.muted));
        spans.push(span(format!(" did not answer ({})", shard.reason), p.muted));
    }
    spans.push(span(
        " · left out of every total, not counted as zero",
        p.muted,
    ));
    Some(line(key, spans))
}

/// `excl. s3`, for totals that leave failed shards out; empty when none failed.
pub fn excluding(failed: &[ShardFailed]) -> String {
    if failed.is_empty() {
        return String::new();
    }
    let names: Vec<&str> = failed.iter().map(|f| f.shard.as_str()).collect();
    format!("excl. {}", names.join(", "))
}

/// The rows of a list of `len` that fit in `rows` lines, keeping `cursor` in view (it sits in
/// the lower half once the list scrolls).
pub fn window(len: usize, cursor: usize, rows: usize) -> Range<usize> {
    let rows = rows.max(1);
    if len <= rows {
        return 0..len;
    }
    let start = cursor.saturating_sub(rows / 2).min(len - rows);
    start..start + rows
}

/// One table row: the cursor's row is highlighted.
pub fn row(key: u64, cells: Vec<TextSpan>, selected: bool, f: &Frame<'_>) -> Node {
    let marker = if selected {
        strong("▌", f.p.accent)
    } else {
        span(" ", f.p.muted)
    };
    let mut spans = vec![marker];
    spans.extend(cells);
    let node = line(key, spans);
    if selected {
        node.class("selected")
    } else {
        node
    }
}

/// A table's header row.
pub fn header(key: u64, columns: &[(&str, usize)], f: &Frame<'_>) -> Node {
    let mut text = String::from(" ");
    for (title, width) in columns {
        text.push_str(&cell(title, *width));
        text.push(' ');
    }
    line(key, vec![strong(text, f.p.muted)])
}

/// A meter of `width` cells filled `part` of `whole`, then the percentage.
pub fn gauge(part: u64, whole: u64, width: usize, f: &Frame<'_>) -> Vec<TextSpan> {
    let (full, empty) = crate::ui::meter(part, whole, width);
    let percent = part.saturating_mul(100) / whole.max(1);
    let color = match percent {
        0..75 => f.p.accent,
        75..90 => f.p.warning,
        _ => f.p.danger,
    };
    vec![
        span(full, color),
        span(empty, f.p.border),
        span(format!(" {percent:>3}%"), f.p.muted),
    ]
}

/// Where a move is in its sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Done,
    Current,
    Pending,
    /// The move aborted: no step of the sequence ran to the end.
    Aborted,
}

/// Each step of `m`'s sequence with where the move is: the steps before its step are done, its
/// step is current (done once the move finished), the rest pending; an aborted move marks
/// every step aborted.
pub fn marks(m: &Move) -> Vec<(&str, Mark)> {
    let at = m.step_index;
    let finished = m.finished_at.is_some() && m.step != ABORTED;
    m.steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let mark = match at {
                None => Mark::Aborted,
                Some(at) if index < at || (index == at && finished) => Mark::Done,
                Some(at) if index == at => Mark::Current,
                Some(_) => Mark::Pending,
            };
            (step.as_str(), mark)
        })
        .collect()
}

fn mark_style(mark: Mark, p: &Palette) -> (&'static str, Rgb) {
    match mark {
        Mark::Done => ("●", p.success),
        Mark::Current => ("◉", p.accent),
        Mark::Pending => ("○", p.border_strong),
        Mark::Aborted => ("✕", p.danger),
    }
}

/// The compact track of a move: `●━●━●━◉━○━○`, the current step brightest.
pub fn track(m: &Move, p: &Palette) -> Vec<TextSpan> {
    let mut spans = Vec::new();
    for (index, (_, mark)) in marks(m).into_iter().enumerate() {
        if index > 0 {
            let color = if mark == Mark::Done || mark == Mark::Current {
                p.success
            } else {
                p.border
            };
            spans.push(span("━", color));
        }
        let (glyph, color) = mark_style(mark, p);
        spans.push(if mark == Mark::Current {
            strong(glyph, color)
        } else {
            span(glyph, color)
        });
    }
    spans
}

/// The named track of a move, for wide pages: `✓ planned › ▶ catching_up › quiescing`.
pub fn named_track(m: &Move, p: &Palette) -> Vec<TextSpan> {
    let mut spans = Vec::new();
    for (index, (step, mark)) in marks(m).into_iter().enumerate() {
        if index > 0 {
            spans.push(span(" › ", p.border));
        }
        spans.push(match mark {
            Mark::Done => span(format!("✓{step}"), p.success),
            Mark::Current => on(format!(" ▶ {step} "), p.on_accent, p.accent),
            Mark::Pending => span(step, p.muted),
            Mark::Aborted => span(step, p.border_strong),
        });
    }
    spans
}

/// The columns `named_track` takes.
pub fn named_width(m: &Move) -> usize {
    let names: usize = m.steps.iter().map(|step| step.chars().count() + 3).sum();
    names + 4
}

/// One line per step for a move's detail: its mark, its name, and for the current step how
/// long it has run.
pub fn step_lines(key: u64, m: &Move, generated_at: OffsetDateTime, p: &Palette) -> Vec<Node> {
    marks(m)
        .into_iter()
        .zip(key..)
        .map(|((step, mark), key)| {
            let (glyph, color) = mark_style(mark, p);
            let mut spans = vec![span(format!(" {glyph} "), color)];
            if mark == Mark::Current {
                spans.push(strong(format!("{step:<16}"), p.accent));
                let ran = between(m.step_started_at, generated_at);
                spans.push(span(format!(" for {ran}"), p.muted));
                if let Some(estimate) = m.estimate_seconds {
                    let estimate = crate::ui::age(estimate);
                    spans.push(span(format!(" · est. {estimate}"), p.muted));
                }
            } else {
                let text_color = if mark == Mark::Done { p.text } else { p.muted };
                spans.push(span(step, text_color));
            }
            line(key, spans)
        })
        .collect()
}

/// A move's state in a word, with its color: `catching_up 4/13`, `done`, `aborted`.
pub fn progress(m: &Move, p: &Palette) -> TextSpan {
    let total = m.steps.len();
    match m.step_index {
        None => strong("✕ aborted", p.danger),
        Some(_) if m.finished_at.is_some() => strong("✓ done", p.success),
        Some(at) => strong(format!("▶ {} {}/{total}", m.step, at + 1), p.accent),
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn moving(step: &str, index: Option<usize>, finished: bool) -> Move {
        let at = OffsetDateTime::UNIX_EPOCH;
        Move {
            id: Uuid::nil(),
            tenant_id: Uuid::nil(),
            org_id: None,
            from: "s1".into(),
            to: "s2".into(),
            mode: "fenced".into(),
            verify_mode: "full".into(),
            step: step.into(),
            steps: ["planned", "copying", "done"].map(String::from).to_vec(),
            step_index: index,
            started_at: at,
            step_started_at: at,
            finished_at: finished.then_some(at),
            fence_attempts: 0,
            estimate_seconds: None,
            abort_requested: false,
            error: None,
        }
    }

    fn of(m: &Move) -> Vec<Mark> {
        marks(m).into_iter().map(|(_, mark)| mark).collect()
    }

    #[test]
    fn the_steps_before_the_current_one_are_done() {
        let copying = moving("copying", Some(1), false);
        assert_eq!(of(&copying), [Mark::Done, Mark::Current, Mark::Pending]);
        let done = moving("done", Some(2), true);
        assert_eq!(of(&done), [Mark::Done; 3]);
        let aborted = moving(ABORTED, None, true);
        assert_eq!(of(&aborted), [Mark::Aborted; 3]);
    }

    #[test]
    fn windows_keep_the_cursor_in_view() {
        assert_eq!(window(5, 4, 10), 0..5);
        assert_eq!(window(100, 0, 10), 0..10);
        assert_eq!(window(100, 50, 10), 45..55);
        assert_eq!(window(100, 99, 10), 90..100);
    }

    #[test]
    fn cells_cut_and_pad() {
        assert_eq!(cell("org-001", 9), "org-001  ");
        assert_eq!(cell("catching_up", 6), "catch…");
        assert_eq!(right("12", 4), "  12");
        assert_eq!(excluding(&[]), "");
        let s3 = ShardFailed {
            shard: "s3".into(),
            reason: "timeout".into(),
        };
        assert_eq!(excluding(&[s3]), "excl. s3");
    }
}
