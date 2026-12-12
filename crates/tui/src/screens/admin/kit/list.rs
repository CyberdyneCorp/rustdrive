//! The table every admin list uses: rows from the server's pages, a cursor, a sort column, a
//! text filter, and the token of the next page (K9, K19).
//!
//! The cursor and the window of rows shown are app state, so they survive a refresh: a
//! refreshed page keeps the cursor on the same row (by [`Row::id`]). Termite's table draws the
//! window with the selected row highlighted; its own cursor stays hidden (K2: single-row
//! selection lives in the app).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Debug;

use termite::{Node, Table, TableColumn, TableOptions, TableRow, TextSpan, TextStyle, Widget};

use super::fmt::clip;
use super::style::{self, Tone};
use crate::keys::Action;

/// Rows a table holds at most; loading more drops the oldest (K19).
pub const MAX_ROWS: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column {
    pub title: &'static str,
    pub width: u16,
}

pub const fn column(title: &'static str, width: u16) -> Column {
    Column { title, width }
}

/// One cell: its text, tone, and the number it sorts by, if it is a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub text: String,
    pub tone: Tone,
    pub number: Option<i128>,
    pub link: Option<String>,
}

impl Cell {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: Tone::Plain,
            number: None,
            link: None,
        }
    }

    pub fn toned(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            tone,
            ..Self::text(text)
        }
    }

    /// A cell that sorts by `number`, shown as `text`.
    pub fn number(text: impl Into<String>, number: impl Into<i128>) -> Self {
        Self {
            number: Some(number.into()),
            ..Self::text(text)
        }
    }

    pub fn muted(text: impl Into<String>) -> Self {
        Self::toned(text, Tone::Muted)
    }

    /// A cell that links to `url` (OSC 8).
    pub fn link(text: impl Into<String>, url: &str) -> Self {
        Self {
            link: Some(url.to_owned()),
            ..Self::toned(text, Tone::Accent)
        }
    }
}

/// A row of a table.
pub trait Row: Clone + Debug + PartialEq + Eq {
    /// The cells, one per column.
    fn cells(&self) -> Vec<Cell>;
    /// What keeps the cursor on this row across a refresh.
    fn id(&self) -> String;
}

/// The sort: a column, and whether it is descending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

/// What a key did to the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// Nothing the list handles.
    Ignored,
    Moved,
    /// The cursor reached the last row and the server has more: load the next page.
    LoadMore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List<R> {
    columns: &'static [Column],
    rows: Vec<R>,
    /// An index into [`List::visible`].
    pub cursor: usize,
    pub sort: Option<Sort>,
    pub filter: String,
    /// The token of the next page.
    pub next: Option<String>,
    /// Older rows were dropped to stay within [`MAX_ROWS`].
    pub dropped: bool,
}

impl<R: Row> List<R> {
    pub fn new(columns: &'static [Column]) -> Self {
        Self {
            columns,
            rows: Vec::new(),
            cursor: 0,
            sort: None,
            filter: String::new(),
            next: None,
            dropped: false,
        }
    }

    pub fn columns(&self) -> &'static [Column] {
        self.columns
    }

    pub fn rows(&self) -> &[R] {
        &self.rows
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Replaces the rows with a first page, keeping the cursor on the row it was on.
    pub fn replace(&mut self, rows: Vec<R>, next: Option<String>) {
        let selected = self.selected().map(Row::id);
        self.rows = rows;
        self.next = next;
        self.dropped = false;
        self.cursor = 0;
        if let Some(id) = selected {
            self.select(|row| row.id() == id);
        }
    }

    /// Adds the next page, dropping the oldest rows past [`MAX_ROWS`].
    pub fn append(&mut self, rows: Vec<R>, next: Option<String>) {
        let selected = self.selected().map(Row::id);
        self.rows.extend(rows);
        self.next = next;
        let excess = self.rows.len().saturating_sub(MAX_ROWS);
        if excess > 0 {
            self.rows.drain(..excess);
            self.dropped = true;
        }
        if let Some(id) = selected {
            self.select(|row| row.id() == id);
        }
    }

    /// Changes the row the cursor is on, if it is shown, in place.
    pub fn update(&mut self, id: &str, row: R) {
        if let Some(slot) = self.rows.iter_mut().find(|r| r.id() == id) {
            *slot = row;
        }
    }

    /// Removes a row.
    pub fn remove(&mut self, id: &str) {
        self.rows.retain(|r| r.id() != id);
        self.clamp();
    }

    /// Adds a row at the top and selects it.
    pub fn insert(&mut self, row: R) {
        let id = row.id();
        self.rows.insert(0, row);
        self.select(|r| r.id() == id);
    }

    /// Indexes into the rows: those the filter keeps, in the sort order.
    pub fn visible(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        let mut shown: Vec<(usize, Vec<Cell>)> = self
            .rows
            .iter()
            .map(Row::cells)
            .enumerate()
            .filter(|(_, cells)| matches(cells, &needle))
            .collect();
        if let Some(sort) = self.sort {
            shown.sort_by(|(_, a), (_, b)| compare(a, b, sort));
        }
        shown.into_iter().map(|(index, _)| index).collect()
    }

    pub fn selected(&self) -> Option<&R> {
        let index = *self.visible().get(self.cursor)?;
        self.rows.get(index)
    }

    /// Puts the cursor on the first shown row matching `found`.
    pub fn select(&mut self, found: impl Fn(&R) -> bool) {
        let visible = self.visible();
        if let Some(at) = visible.iter().position(|i| found(&self.rows[*i])) {
            self.cursor = at;
        }
        self.clamp();
    }

    fn clamp(&mut self) {
        let last = self.visible().len().saturating_sub(1);
        self.cursor = self.cursor.min(last);
    }

    /// Moves the cursor for a list key.
    pub fn on_action(&mut self, action: Action) -> Moved {
        let last = self.visible().len().saturating_sub(1);
        self.cursor = match action {
            Action::Down => (self.cursor + 1).min(last),
            Action::Up => self.cursor.saturating_sub(1),
            Action::Top => 0,
            Action::Bottom => last,
            _ => return Moved::Ignored,
        };
        let at_end = self.cursor == last && matches!(action, Action::Down | Action::Bottom);
        if at_end && self.next.is_some() {
            Moved::LoadMore
        } else {
            Moved::Moved
        }
    }

    /// `s`: sorts by the next column, ascending then descending, then back to the server's
    /// order.
    pub fn cycle_sort(&mut self) {
        let selected = self.selected().map(Row::id);
        self.sort = match self.sort {
            None => Some(Sort {
                column: 0,
                descending: false,
            }),
            Some(Sort {
                column,
                descending: false,
            }) => Some(Sort {
                column,
                descending: true,
            }),
            Some(Sort { column, .. }) if column + 1 < self.columns.len() => Some(Sort {
                column: column + 1,
                descending: false,
            }),
            Some(_) => None,
        };
        if let Some(id) = selected {
            self.select(|row| row.id() == id);
        }
    }

    pub fn set_filter(&mut self, filter: &str) {
        filter.trim().clone_into(&mut self.filter);
        self.cursor = 0;
        self.clamp();
    }

    /// The table, `height` rows of it around the cursor, highlighted when `focused`.
    pub fn view(&self, key: u64, height: usize, focused: bool) -> Node {
        let visible = self.visible();
        let start = (self.cursor + 1).saturating_sub(height);
        let window = visible.iter().enumerate().skip(start).take(height);
        let mut styled = BTreeMap::new();
        let room = self.room(style::width());
        let rows = window
            .map(|(at, index)| {
                let row_key = at as u64 + 1;
                let cells = fit(self.rows[*index].cells(), &room);
                let selected = (at == self.cursor).then_some(focused);
                for (column, cell) in (0_u64..).zip(&cells) {
                    styled.insert((row_key, column), cell_spans(cell, selected));
                }
                let texts = cells.into_iter().map(|cell| cell.text);
                TableRow::new(row_key, (0_u64..).zip(texts))
            })
            .collect();
        let options = TableOptions {
            height: u16::try_from(height + 1).unwrap_or(u16::MAX),
            ..TableOptions::default()
        };
        let table = Table::new(self.headers(), rows, options)
            .with_styled_cells(styled)
            .with_cursor_visible(false);
        Node::widget(key, Widget::table(table))
    }

    /// The columns each cell may fill: its column's width, or less where the column runs past
    /// `width`, the columns the table may use.
    fn room(&self, width: Option<u16>) -> Vec<usize> {
        let mut start = 0_usize;
        self.columns
            .iter()
            .map(|column| {
                let own = usize::from(column.width);
                let left = width.map_or(own, |w| usize::from(w).saturating_sub(start));
                // Termite pads each cell with one column on its right.
                start += own + 1;
                own.min(left)
            })
            .collect()
    }

    fn headers(&self) -> Vec<TableColumn> {
        (0_u64..)
            .zip(self.columns)
            .map(|(index, column)| {
                let arrow = match self.sort {
                    Some(sort) if sort.column as u64 == index && sort.descending => " ▼",
                    Some(sort) if sort.column as u64 == index => " ▲",
                    _ => "",
                };
                TableColumn {
                    key: index,
                    header: format!("{}{arrow}", column.title),
                    width: column.width,
                    footer: None,
                }
            })
            .collect()
    }

    /// The line under the table: what is shown, the sort, the filter, and whether there is
    /// more.
    pub fn status(&self) -> String {
        let shown = self.visible().len();
        let mut parts = vec![match (shown, self.rows.len()) {
            (0, 0) => "no rows".to_owned(),
            (shown, total) if shown == total => format!("{} of {total}", self.cursor + 1),
            (0, total) => format!("none of {total} match"),
            (shown, total) => format!("{} of {shown} ({total} loaded)", self.cursor + 1),
        }];
        if let Some(sort) = self.sort {
            let order = if sort.descending { "▼" } else { "▲" };
            let title = self.columns.get(sort.column).map_or("", |c| c.title);
            parts.push(format!("sorted by {title} {order}"));
        }
        if !self.filter.is_empty() {
            parts.push(format!("filter \"{}\"", self.filter));
        }
        if self.next.is_some() {
            parts.push("more below".to_owned());
        }
        if self.dropped {
            parts.push(format!("oldest rows dropped (max {MAX_ROWS})"));
        }
        parts.join(" · ")
    }
}

/// `cells` cut to `room`, each ending in `…` when cut, so a value cut at its column or at the
/// frame's edge says so.
fn fit(cells: Vec<Cell>, room: &[usize]) -> Vec<Cell> {
    cells
        .into_iter()
        .zip(room.iter().copied().chain(std::iter::repeat(usize::MAX)))
        .map(|(cell, width)| Cell {
            text: clip(&cell.text, width),
            ..cell
        })
        .collect()
}

fn matches(cells: &[Cell], needle: &str) -> bool {
    needle.is_empty() || cells.iter().any(|c| c.text.to_lowercase().contains(needle))
}

fn compare(a: &[Cell], b: &[Cell], sort: Sort) -> Ordering {
    let (a, b) = (a.get(sort.column), b.get(sort.column));
    let order = if let (Some(x), Some(y)) = (a.and_then(|c| c.number), b.and_then(|c| c.number)) {
        x.cmp(&y)
    } else {
        let text = |c: Option<&Cell>| c.map(|c| c.text.to_lowercase()).unwrap_or_default();
        text(a).cmp(&text(b))
    };
    if sort.descending {
        order.reverse()
    } else {
        order
    }
}

/// A cell's spans; `selected` is `Some(focused)` on the cursor's row.
fn cell_spans(cell: &Cell, selected: Option<bool>) -> Vec<TextSpan> {
    let mut span = match &cell.link {
        Some(url) => style::link(cell.text.clone(), url),
        None => style::span(cell.text.clone(), cell.tone),
    };
    if let Some(focused) = selected {
        span.style = TextStyle {
            background: Some(style::selected(focused)),
            bold: Some(true),
            ..span.style
        };
    }
    vec![span]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Item(&'static str, i64);

    impl Row for Item {
        fn cells(&self) -> Vec<Cell> {
            vec![Cell::text(self.0), Cell::number(self.1.to_string(), self.1)]
        }
        fn id(&self) -> String {
            self.0.to_owned()
        }
    }

    const COLUMNS: &[Column] = &[column("Name", 10), column("Size", 6)];

    fn list() -> List<Item> {
        let mut list = List::new(COLUMNS);
        list.replace(
            vec![Item("b", 10), Item("a", 9), Item("c", 100)],
            Some("p2".into()),
        );
        list
    }

    fn names(list: &List<Item>) -> Vec<&str> {
        list.visible().iter().map(|i| list.rows()[*i].0).collect()
    }

    #[test]
    fn a_cell_cut_at_its_column_or_the_frame_edge_ends_in_an_ellipsis() {
        let list = list();
        // Name gets 10 columns and its padding; Size starts at 11.
        assert_eq!(list.room(None), [10, 6]);
        assert_eq!(list.room(Some(14)), [10, 3]);
        assert_eq!(list.room(Some(8)), [8, 0]);
        let cells = vec![
            Cell::text("quarterly-report.pdf"),
            Cell::number("123456", 123_456),
        ];
        let fitted = fit(cells, &list.room(Some(14)));
        assert_eq!(fitted[0].text, "quarterly…");
        assert_eq!(fitted[1].text, "12…");
        assert_eq!(
            fitted[1].number,
            Some(123_456),
            "sorting still sees the whole value"
        );
        let short = fit(vec![Cell::text("a"), Cell::text("9")], &list.room(None));
        assert_eq!((short[0].text.as_str(), short[1].text.as_str()), ("a", "9"));
    }

    #[test]
    fn sorting_cycles_through_columns_and_orders() {
        let mut list = list();
        list.cycle_sort();
        assert_eq!(names(&list), ["a", "b", "c"]);
        list.cycle_sort();
        assert_eq!(names(&list), ["c", "b", "a"]);
        list.cycle_sort();
        // Numbers sort as numbers, not text.
        assert_eq!(names(&list), ["a", "b", "c"]);
        // The cursor stayed on "b".
        assert_eq!(list.status(), "2 of 3 · sorted by Size ▲ · more below");
        list.cycle_sort();
        list.cycle_sort();
        assert_eq!(list.sort, None);
        assert_eq!(names(&list), ["b", "a", "c"]);
    }

    #[test]
    fn the_cursor_stays_on_its_row_through_a_sort_and_a_refresh() {
        let mut list = list();
        list.on_action(Action::Down);
        assert_eq!(list.selected(), Some(&Item("a", 9)));
        list.cycle_sort();
        assert_eq!(list.selected(), Some(&Item("a", 9)));
        list.replace(vec![Item("z", 1), Item("a", 9)], None);
        assert_eq!(list.selected(), Some(&Item("a", 9)));
    }

    #[test]
    fn the_filter_matches_any_cell() {
        let mut list = list();
        list.set_filter("10");
        assert_eq!(names(&list), ["b", "c"]);
        assert_eq!(
            list.status(),
            "1 of 2 (3 loaded) · filter \"10\" · more below"
        );
        list.set_filter("nothing");
        assert_eq!(list.selected(), None);
        assert!(list.status().starts_with("none of 3 match"));
    }

    #[test]
    fn reaching_the_end_asks_for_the_next_page() {
        let mut list = list();
        assert_eq!(list.on_action(Action::Down), Moved::Moved);
        assert_eq!(list.on_action(Action::Bottom), Moved::LoadMore);
        list.append(vec![Item("d", 1)], None);
        assert_eq!(list.selected(), Some(&Item("c", 100)));
        assert_eq!(list.on_action(Action::Down), Moved::Moved);
        assert_eq!(list.on_action(Action::Down), Moved::Moved);
        assert_eq!(list.on_action(Action::Open), Moved::Ignored);
    }

    #[test]
    fn appending_past_the_cap_drops_the_oldest_rows() {
        #[derive(Debug, Clone, PartialEq, Eq)]
        struct N(usize);
        impl Row for N {
            fn cells(&self) -> Vec<Cell> {
                vec![Cell::text(self.0.to_string())]
            }
            fn id(&self) -> String {
                self.0.to_string()
            }
        }
        const ONE: &[Column] = &[column("N", 6)];
        let mut list = List::new(ONE);
        list.replace((0..MAX_ROWS).map(N).collect(), Some("more".into()));
        list.append(vec![N(MAX_ROWS)], None);
        assert_eq!(list.rows().len(), MAX_ROWS);
        assert_eq!(list.rows()[0], N(1));
        assert!(list.dropped);
        assert!(list.status().contains("oldest rows dropped"));
    }
}
