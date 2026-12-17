//! A table loaded page by page from one list endpoint: the [`List`] and its [`Load`], with the
//! keys every such screen shares (moving, `s` sort, `f` filter, loading the next page at the
//! end). The screens that are only such a table (credits' ledger, aliases, access keys, sites)
//! keep their own requests and add their own actions.

use termite::Node;

use super::dialog::{Dialog, Field, Intent};
use super::list::{Column, List, Moved, Row};
use super::load::Load;
use super::style::{Lines, Tone};
use super::{Shared, failure, top};
use crate::cmd::Cmd as RootCmd;
use crate::keys::Action as RootAction;
use crate::remote::RemoteResult;
use crate::remote::admin::types::Page;
use crate::screens::admin::{Action, Screen};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paged<R> {
    pub list: List<R>,
    pub load: Load,
}

/// What a key did to the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handled {
    /// Not a table key: the screen handles it.
    No,
    /// Handled; these commands follow.
    Yes(Vec<RootCmd>),
    /// The end of the table was reached and there is more: load the next page.
    More,
}

impl<R: Row> Paged<R> {
    pub fn new(columns: &'static [Column]) -> Self {
        Self {
            list: List::new(columns),
            load: Load::default(),
        }
    }

    /// Starts a load: its number and page token (the next page when `more`), unless one is in
    /// flight.
    pub fn begin(&mut self, more: bool) -> Option<(u64, Option<String>)> {
        let page = if more { self.list.next.clone() } else { None };
        self.load.begin().map(|request| (request, page))
    }

    /// Whether the answer to `request` came after the query changed ([`Load::restart`]): it is
    /// dropped, and the caller asks again.
    pub fn superseded(&mut self, request: u64) -> bool {
        self.load.requery && self.load.accept(request) && self.load.superseded()
    }

    /// Takes a page that answers `request`; a stale one is dropped.
    pub fn loaded(
        &mut self,
        screen: Screen,
        request: u64,
        more: bool,
        result: RemoteResult<Page<R>>,
    ) -> Vec<RootCmd> {
        if !self.load.accept(request) {
            return Vec::new();
        }
        match result {
            Ok(page) if more => {
                self.list.append(page.rows, page.next);
                self.load.succeeded();
                Vec::new()
            }
            Ok(page) => {
                self.list.replace(page.rows, page.next);
                self.load.succeeded();
                Vec::new()
            }
            Err(error) => {
                self.load.failed(&error);
                failure(screen, error)
            }
        }
    }

    /// The keys every table shares.
    pub fn on_action(
        &mut self,
        shared: &mut Shared,
        screen: Screen,
        action: &RootAction,
    ) -> Handled {
        match action {
            RootAction::Admin(Action::Sort) => {
                self.list.cycle_sort();
                Handled::Yes(Vec::new())
            }
            RootAction::Admin(Action::Filter) => Handled::Yes(shared.open(Dialog::form(
                screen,
                "Filter",
                Intent::Filter(screen),
                vec![Field::text("Contains", self.list.filter.clone()).hint("empty: every row")],
            ))),
            RootAction::Admin(_) => Handled::No,
            other => match self.list.on_action(*other) {
                Moved::LoadMore => Handled::More,
                Moved::Moved => Handled::Yes(Vec::new()),
                Moved::Ignored => Handled::No,
            },
        }
    }

    /// The filter dialog was submitted.
    pub fn filtered(&mut self, shared: &mut Shared, values: &[String]) -> Vec<RootCmd> {
        self.list
            .set_filter(values.first().map_or("", String::as_str));
        shared.close()
    }

    /// The table under `out`, then its status line, or `empty` when there are no rows.
    pub fn view(&self, out: &mut Lines, height: usize, empty: &str) {
        out.node(|key| self.list.view(key, height, true));
        if self.list.is_empty() && self.load.loaded {
            out.text(empty, Tone::Muted);
        } else {
            out.text(self.list.status(), Tone::Muted);
        }
    }

    /// The screen's top lines and the table.
    pub fn screen(&self, shared: &Shared, screen: Screen, detail: &str, empty: &str) -> Node {
        let mut out = Lines::new(screen.key_base());
        top(&mut out, shared, screen, detail, &self.load);
        self.view(&mut out, super::ROWS, empty);
        out.column()
    }

    pub fn forget(&mut self) {
        let request = self.load.request;
        *self = Self::new(self.list.columns());
        self.load.request = request + 1;
    }
}
