//! Admin → Sites (K9): the published sites, read-only, each URL a link (OSC 8) the terminal
//! opens. `Enter` shows a site in full.

use termite::Node;

use super::kit::Shared;
use super::kit::dialog::{Dialog, Line};
use super::kit::fmt::{self, stamp};
use super::kit::list::{Cell, Column, Row, column};
use super::kit::paged::{Handled, Paged};
use super::kit::style::{Tone, badge};
use super::{Action, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{Page, Site};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::Sites.id()];

pub const BINDINGS: &[Binding] = &[screen_key(
    Action::Open,
    "Show the site",
    &[&[Key::Enter]],
    HERE,
    needs::SITES,
)];

const COLUMNS: &[Column] = &[
    column("Site", 16),
    column("Target", 9),
    column("State", 14),
    column("URL", 40),
    column("Published", 12),
];

fn state_tone(state: &str) -> Tone {
    match state {
        "published" => Tone::Ok,
        "building" => Tone::Warn,
        "failed" => Tone::Bad,
        _ => Tone::Muted,
    }
}

impl Row for Site {
    fn cells(&self) -> Vec<Cell> {
        let tone = state_tone(&self.state);
        vec![
            Cell::toned(&self.slug, Tone::Strong),
            Cell::text(&self.target),
            Cell::toned(badge(&self.state, tone), tone),
            Cell::link(fmt::clip(&self.url, 40), &self.url),
            Cell::muted(stamp(self.published_at)),
        ]
    }

    fn id(&self) -> String {
        format!("{}/{}", self.folder, self.target)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub table: Paged<Site>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            table: Paged::new(COLUMNS),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        more: bool,
        result: RemoteResult<Page<Site>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load { request: u64, page: Option<String> },
}

impl State {
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let begun = self.table.begin(more);
        begun
            .map(|(request, page)| RootCmd::Admin(AdminCmd::Sites(Cmd::Load { request, page })))
            .into_iter()
            .collect()
    }

    fn open(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(site) = self.table.list.selected() else {
            return Vec::new();
        };
        let body = vec![
            Line::plain(format!("Site       {}", site.slug)),
            Line::plain(format!("Target     {}", site.target)),
            Line::new(
                format!("State      {}", site.state),
                state_tone(&site.state),
            ),
            Line::link(format!("URL        {}", site.url), &site.url),
            Line::plain(format!("Folder     {}", site.folder)),
            Line::plain(format!("Published  {}", fmt::when(site.published_at))),
        ];
        shared.open(Dialog::detail(Screen::Sites, "Site", body, None))
    }
}

pub fn update(state: &mut State, _shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    let Msg::Loaded {
        request,
        more,
        result,
    } = msg;
    state.table.loaded(Screen::Sites, request, more, result)
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.load(false)
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match self.table.on_action(shared, Screen::Sites, &action) {
            Handled::Yes(cmds) => cmds,
            Handled::More => self.load(true),
            Handled::No => match action {
                RootAction::Admin(Action::Reload) => self.load(false),
                RootAction::Admin(Action::Open) => self.open(shared),
                _ => Vec::new(),
            },
        }
    }

    fn submit(
        &mut self,
        shared: &mut Shared,
        _intent: super::kit::dialog::Intent,
        values: Vec<String>,
    ) -> Vec<RootCmd> {
        self.table.filtered(shared, &values)
    }

    fn interrupted(&mut self) {
        self.table.load.interrupted();
    }

    fn forget(&mut self) {
        self.table.forget();
    }

    fn view(&self, shared: &Shared) -> Node {
        self.table.screen(
            shared,
            Screen::Sites,
            "published folders · links open in the browser",
            "No published sites.",
        )
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    let Cmd::Load { request, page } = cmd;
    let more = page.is_some();
    Msg::Loaded {
        request,
        more,
        result: remote.list_sites(page).await,
    }
}
