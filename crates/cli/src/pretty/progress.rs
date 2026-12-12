//! The transfer progress bar of `cp` and `sync` (visual-refresh V4): Termite's progress
//! indicator, redrawn in place on stderr with `\r` at most ten times a second, and cleared
//! when the transfer ends (or fails). Hidden unless styling says stderr is a terminal.

use std::io::Write;
use std::time::{Duration, Instant};

use super::render::{self, PROGRESS_WIDTH};
use super::text::{Span, human_size};

/// The least time between two redraws.
const INTERVAL: Duration = Duration::from_millis(100);
/// Clears from the cursor to the end of the line.
const CLEAR_LINE: &str = "\x1b[K";
/// The narrowest bar worth drawing: a short track and its percentage.
const MIN_BAR: usize = 12;

/// The columns of the terminal the process runs on, when it has one.
pub fn terminal_columns() -> Option<usize> {
    crossterm::terminal::size()
        .ok()
        .map(|(columns, _)| usize::from(columns))
        .filter(|columns| *columns > 0)
}

/// A progress bar on one stream, or nothing.
pub struct Progress<'a> {
    out: Option<&'a mut dyn Write>,
    /// The terminal's width; `None` when unknown, and the bar takes its widest form.
    columns: Option<usize>,
    total: u64,
    started: Instant,
    last_draw: Option<Instant>,
}

impl std::fmt::Debug for Progress<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Progress")
            .field("shown", &self.out.is_some())
            .field("total", &self.total)
            .finish_non_exhaustive()
    }
}

impl<'a> Progress<'a> {
    /// A bar drawn on `out` when `shown`, else one that draws nothing.
    pub fn new(shown: bool, out: &'a mut dyn Write) -> Self {
        Self {
            out: shown.then_some(out),
            columns: None,
            total: 0,
            started: Instant::now(),
            last_draw: None,
        }
    }

    /// Fits the bar in a terminal `columns` wide, so the `\r` redraw never wraps.
    #[must_use]
    pub fn fit(mut self, columns: Option<usize>) -> Self {
        self.columns = columns;
        self
    }

    /// The transfer's size in bytes.
    pub fn set_length(&mut self, total: u64) {
        self.total = total;
    }

    /// `done` bytes are transferred.
    pub fn set_position(&mut self, done: u64) {
        self.draw_at(done, Instant::now());
    }

    fn draw_at(&mut self, done: u64, now: Instant) {
        let due = self.last_draw.is_none_or(|last| now - last >= INTERVAL);
        let Some(out) = self.out.as_deref_mut().filter(|_| due) else {
            return;
        };
        let Some(line) = line(done, self.total, now - self.started, self.columns) else {
            return;
        };
        // A progress bar that cannot be drawn is not worth failing the transfer.
        let _ = write!(out, "\r{line}{CLEAR_LINE}").and_then(|()| out.flush());
        self.last_draw = Some(now);
    }
}

impl Drop for Progress<'_> {
    /// Clears the bar, however the transfer ended.
    fn drop(&mut self) {
        if let (Some(out), Some(_)) = (self.out.as_deref_mut(), self.last_draw) {
            let _ = write!(out, "\r{CLEAR_LINE}").and_then(|()| out.flush());
        }
    }
}

/// `━━━━╺━━━━  42%  12.0 MiB / 28.5 MiB  3.1 MiB/s`, narrowed to fit `columns`; `None` when
/// not even the narrowest bar fits.
fn line(done: u64, total: u64, elapsed: Duration, columns: Option<usize>) -> Option<String> {
    let rate = rate(done, elapsed);
    let text = format!(
        " {} / {}  {}/s",
        human_size(done),
        human_size(total),
        human_size(rate)
    );
    let (bar_width, with_text) = layout(columns, text.chars().count())?;
    let bar = render::progress(done, total, bar_width)?;
    if !with_text {
        return Some(bar);
    }
    let text = render::lines(&[vec![Span::muted(text)]])?;
    Some(format!("{bar}{text}"))
}

/// The bar's width and whether the text follows it, in a terminal `columns` wide. The last
/// column stays free: writing it makes some terminals wrap.
fn layout(columns: Option<usize>, text_width: usize) -> Option<(usize, bool)> {
    let Some(columns) = columns else {
        return Some((PROGRESS_WIDTH, true));
    };
    let room = columns.saturating_sub(1);
    if room >= MIN_BAR + text_width {
        Some(((room - text_width).min(PROGRESS_WIDTH), true))
    } else if room >= MIN_BAR {
        Some((room.min(PROGRESS_WIDTH), false))
    } else {
        None
    }
}

/// Bytes a second so far.
fn rate(done: u64, elapsed: Duration) -> u64 {
    let millis = u64::try_from(elapsed.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    done.saturating_mul(1000) / millis
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pretty::strip;

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    #[test]
    fn redraws_in_place_at_most_ten_times_a_second_and_clears_at_the_end() {
        let mut err = Vec::new();
        {
            let mut progress = Progress::new(true, &mut err);
            progress.set_length(4096);
            let start = progress.started;
            progress.draw_at(1024, start);
            progress.draw_at(2048, start + Duration::from_millis(50));
            progress.draw_at(3072, start + Duration::from_millis(120));
        }
        let printed = text(&err);
        assert_eq!(printed.matches('\r').count(), 3, "two draws and the clear");
        assert!(printed.contains("25%"), "{printed:?}");
        assert!(!printed.contains("50%"), "throttled: {printed:?}");
        assert!(printed.contains("75%"), "{printed:?}");
        assert!(printed.contains("3.0 KiB / 4.0 KiB"), "{printed:?}");
        assert!(printed.ends_with("\r\x1b[K"), "{printed:?}");
    }

    /// Review fix: a bar wider than the terminal wrapped, and `\r` stopped redrawing in place.
    #[test]
    fn the_bar_fits_the_terminal_and_leaves_its_last_column_free() {
        let elapsed = Duration::from_secs(1);
        let unknown = strip(&line(1024, 4096, elapsed, None).unwrap());
        let text = " 1.0 KiB / 4.0 KiB  1.0 KiB/s";
        assert!(unknown.ends_with(text), "{unknown}");
        assert_eq!(
            unknown.chars().count(),
            PROGRESS_WIDTH + text.len(),
            "{unknown}"
        );
        for columns in [80, 60, 50, 30, 13] {
            let drawn = strip(&line(1024, 4096, elapsed, Some(columns)).unwrap());
            assert!(drawn.chars().count() < columns, "{columns}: {drawn:?}");
            assert!(drawn.contains("25%"), "{columns}: {drawn:?}");
        }
        assert!(strip(&line(1024, 4096, elapsed, Some(60)).unwrap()).contains("1.0 KiB / 4.0 KiB"));
        assert_eq!(line(1024, 4096, elapsed, Some(12)), None);
    }

    #[test]
    fn a_fitted_bar_draws_within_the_terminal() {
        let mut err = Vec::new();
        {
            let mut progress = Progress::new(true, &mut err).fit(Some(40));
            progress.set_length(4096);
            progress.set_position(1024);
        }
        let printed = strip(&text(&err));
        let drawn = printed.trim_start_matches('\r').split('\r').next().unwrap();
        assert!(drawn.chars().count() < 40, "{printed:?}");
    }

    #[test]
    fn a_hidden_bar_writes_nothing() {
        let mut err = Vec::new();
        {
            let mut progress = Progress::new(false, &mut err);
            progress.set_length(10);
            progress.set_position(5);
        }
        assert_eq!(err, b"");
    }

    #[test]
    fn the_rate_is_bytes_a_second() {
        assert_eq!(rate(3000, Duration::from_secs(3)), 1000);
        assert_eq!(rate(5, Duration::ZERO), 5000);
    }
}
