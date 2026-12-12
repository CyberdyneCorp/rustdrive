//! Admin → Credits (K9): the tenant's Arweave credit balance and its ledger, read-only. Amounts
//! are shown in AR (the server counts winston); grants and refunds are green, reservations and
//! settlements amber.

use termite::Node;

use super::kit::fmt::{self, stamp};
use super::kit::list::{Cell, Column, Row, column};
use super::kit::paged::{Handled, Paged};
use super::kit::style::{Lines, Tone, span};
use super::kit::{ROWS, Shared, top};
use super::{Action, Cmd as AdminCmd, Panel, Screen};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding};
use crate::remote::admin::types::{Credits, LedgerEntry, Page};
use crate::remote::{Remote, RemoteResult};

pub const BINDINGS: &[Binding] = &[];

const COLUMNS: &[Column] = &[
    column("When", 12),
    column("Entry", 8),
    column("Amount", 16),
    column("Reference", 28),
    column("By", 10),
];

impl Row for LedgerEntry {
    fn cells(&self) -> Vec<Cell> {
        let tone = match self.kind.as_str() {
            "grant" | "refund" => Tone::Ok,
            _ => Tone::Warn,
        };
        let winston: i128 = self.amount.parse().unwrap_or_default();
        vec![
            Cell::muted(stamp(self.at)),
            Cell::toned(&self.kind, tone),
            Cell {
                number: Some(winston),
                ..Cell::toned(fmt::ar(&self.amount), tone)
            },
            Cell::muted(self.reference.clone().unwrap_or_default()),
            Cell::muted(self.actor.clone().unwrap_or_else(|| "system".to_owned())),
        ]
    }

    fn id(&self) -> String {
        format!("{}{}{}", self.at, self.kind, self.amount)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub balance: Option<String>,
    pub ledger: Paged<LedgerEntry>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            balance: None,
            ledger: Paged::new(COLUMNS),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        more: bool,
        result: RemoteResult<Credits>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load { request: u64, page: Option<String> },
}

impl State {
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let begun = self.ledger.begin(more);
        begun
            .map(|(request, page)| RootCmd::Admin(AdminCmd::Credits(Cmd::Load { request, page })))
            .into_iter()
            .collect()
    }
}

pub fn update(state: &mut State, _shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    let Msg::Loaded {
        request,
        more,
        result,
    } = msg;
    let page = result.map(|credits| {
        if state.ledger.load.request == request {
            state.balance = Some(credits.balance);
        }
        credits.ledger
    });
    let page: RemoteResult<Page<LedgerEntry>> = page;
    state.ledger.loaded(Screen::Credits, request, more, page)
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.load(false)
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match self.ledger.on_action(shared, Screen::Credits, &action) {
            Handled::Yes(cmds) => cmds,
            Handled::More => self.load(true),
            Handled::No if action == RootAction::Admin(Action::Reload) => self.load(false),
            Handled::No => Vec::new(),
        }
    }

    fn submit(
        &mut self,
        shared: &mut Shared,
        _intent: super::kit::dialog::Intent,
        values: Vec<String>,
    ) -> Vec<RootCmd> {
        self.ledger.filtered(shared, &values)
    }

    fn interrupted(&mut self) {
        self.ledger.load.interrupted();
    }

    fn forget(&mut self) {
        self.balance = None;
        self.ledger.forget();
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Credits.key_base());
        top(
            &mut out,
            shared,
            Screen::Credits,
            "read-only · pays for Arweave uploads",
            &self.ledger.load,
        );
        if let Some(balance) = &self.balance {
            let tone = if balance.trim_start_matches('-') == "0" || balance.starts_with('-') {
                Tone::Bad
            } else {
                Tone::Ok
            };
            out.spans(vec![
                span("Balance  ", Tone::Muted),
                span(fmt::ar(balance), tone),
                span(format!("   ({balance} winston)"), Tone::Muted),
            ]);
        }
        out.blank();
        self.ledger
            .view(&mut out, ROWS - 2, "No ledger entries yet.");
        out.column()
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    let Cmd::Load { request, page } = cmd;
    let more = page.is_some();
    Msg::Loaded {
        request,
        more,
        result: remote.credits(page).await,
    }
}
