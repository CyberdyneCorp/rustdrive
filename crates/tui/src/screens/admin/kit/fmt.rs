//! Text for the admin tables: times, sizes and amounts, formatted the same on every screen.

use time::OffsetDateTime;
use time::macros::format_description;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// `2026-01-01 09:30` (UTC, as the server stores it).
pub fn when(at: OffsetDateTime) -> String {
    at.format(format_description!("[year]-[month]-[day] [hour]:[minute]"))
        .unwrap_or_default()
}

/// `01-01 09:30`: [`when`] without the year, for table cells.
pub fn stamp(at: OffsetDateTime) -> String {
    at.format(format_description!("[month]-[day] [hour]:[minute]"))
        .unwrap_or_default()
}

/// `01-01`: the day alone, for the narrow tables of split screens.
pub fn day(at: OffsetDateTime) -> String {
    at.format(format_description!("[month]-[day]"))
        .unwrap_or_default()
}

/// [`when`], or `—` when there is no time.
pub fn maybe(at: Option<OffsetDateTime>) -> String {
    at.map_or_else(|| "—".to_owned(), when)
}

/// Bytes in binary units, such as `1.2 MiB`.
pub fn size(bytes: u64) -> String {
    crate::screens::browser::human_size(bytes)
}

/// Winston (as the server's decimal string) in AR with four decimals; the winston string
/// itself when it is not a number.
pub fn ar(winston: &str) -> String {
    const WINSTON_PER_AR: i128 = 1_000_000_000_000;
    let Ok(value) = winston.parse::<i128>() else {
        return winston.to_owned();
    };
    let sign = if value < 0 { "-" } else { "" };
    let value = value.unsigned_abs();
    let whole = value / WINSTON_PER_AR.unsigned_abs();
    let fraction = (value % WINSTON_PER_AR.unsigned_abs()) / 100_000_000;
    format!("{sign}{whole}.{fraction:04} AR")
}

/// `text` cut to `width` terminal columns, ending in `…` when cut. It cuts between graphemes,
/// so an accent or an emoji sequence is kept or dropped whole, and counts wide characters as
/// two columns.
pub fn clip(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let room = width.saturating_sub(1);
    let mut used = 0;
    let mut kept = String::new();
    for grapheme in text.graphemes(true) {
        let columns = grapheme.width();
        if used + columns > room {
            break;
        }
        used += columns;
        kept.push_str(grapheme);
    }
    if width > 0 {
        kept.push('…');
    }
    kept
}

/// The first eight characters of an ID, enough to tell rows apart.
pub fn short(id: &uuid::Uuid) -> String {
    id.simple().to_string()[..8].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winston_reads_as_ar() {
        assert_eq!(ar("2450000000000"), "2.4500 AR");
        assert_eq!(ar("-1800000000000"), "-1.8000 AR");
        assert_eq!(ar("12"), "0.0000 AR");
        assert_eq!(ar("n/a"), "n/a");
    }

    #[test]
    fn long_text_is_clipped_with_an_ellipsis() {
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
    }

    #[test]
    fn clip_cuts_between_graphemes_and_counts_columns() {
        assert_eq!(clip("abc", 1), "…");
        assert_eq!(clip("abc", 0), "");
        // "é" as e + combining acute stays whole; a wide character counts two columns.
        assert_eq!(clip("cafe\u{301} au lait", 5), "cafe\u{301}…");
        assert_eq!(clip("日本語のファイル", 7), "日本語…");
        assert_eq!(clip("👩‍👩‍👧 family", 3), "👩‍👩‍👧…");
    }
}
