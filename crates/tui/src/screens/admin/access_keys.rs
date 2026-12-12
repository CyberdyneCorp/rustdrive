//! Admin → Access keys (K9): the caller's S3 and WebDAV keys. `a` creates one (kind, label,
//! read-only) and shows its secret once, with `c` to copy it; closing that dialog drops the
//! secret from the state. `x` revokes a key after a confirmation.

use termite::Node;

use super::kit::Shared;
use super::kit::dialog::{Dialog, Field, Intent, Line};
use super::kit::fmt::stamp;
use super::kit::list::{Cell, Column, Row, column};
use super::kit::paged::{Handled, Paged};
use super::kit::style::{Tone, badge};
use super::{Action, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{AccessKey, CreatedKey, KeyKind, NewAccessKey, Page};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::AccessKeys.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::Add,
        "Create an access key",
        &[&[Key::Char('a')]],
        HERE,
        needs::WRITE,
    ),
    screen_key(
        Action::Remove,
        "Revoke the access key",
        &[&[Key::Char('x')]],
        HERE,
        needs::WRITE,
    ),
];

const COLUMNS: &[Column] = &[
    column("Key ID", 22),
    column("Kind", 7),
    column("Label", 20),
    column("Access", 12),
    column("Created", 12),
    column("Last used", 12),
];

const KINDS: &[&str] = &["s3", "webdav"];

impl Row for AccessKey {
    fn cells(&self) -> Vec<Cell> {
        let access = if self.read_only {
            Cell::toned(badge("read-only", Tone::Muted), Tone::Muted)
        } else {
            Cell::toned(badge("read-write", Tone::Warn), Tone::Warn)
        };
        let used = match self.last_used_at {
            Some(at) => Cell::muted(stamp(at)),
            None => Cell::muted("never"),
        };
        vec![
            Cell::toned(&self.id, Tone::Strong),
            Cell::text(self.kind.name()),
            Cell::text(&self.label),
            access,
            Cell::muted(stamp(self.created_at)),
            used,
        ]
    }

    fn id(&self) -> String {
        self.id.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub table: Paged<AccessKey>,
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
        result: RemoteResult<Page<AccessKey>>,
    },
    Created(RemoteResult<CreatedKey>),
    Revoked {
        id: String,
        result: RemoteResult<()>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load { request: u64, page: Option<String> },
    Create(NewAccessKey),
    Revoke(String),
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::AccessKeys(cmd))
}

impl State {
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let begun = self.table.begin(more);
        begun
            .map(|(request, page)| cmd(Cmd::Load { request, page }))
            .into_iter()
            .collect()
    }

    fn revoke(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(key) = self.table.list.selected() else {
            return Vec::new();
        };
        let body = vec![
            Line::plain(format!(
                "Revoke the {} key {} ({})?",
                key.kind.name(),
                key.id,
                key.label
            )),
            Line::new(
                "Clients using it are refused from now on. There is no undo.",
                Tone::Warn,
            ),
        ];
        shared.open(Dialog::confirm(
            Screen::AccessKeys,
            "Revoke an access key",
            Intent::RevokeKey(key.id.clone()),
            body,
        ))
    }

    fn create(shared: &mut Shared, values: &[String]) -> Vec<RootCmd> {
        let kind = match values.first().map(String::as_str) {
            Some("webdav") => KeyKind::Webdav,
            _ => KeyKind::S3,
        };
        let label = values.get(1).map_or("", |v| v.trim()).to_owned();
        if label.is_empty() || label.chars().count() > 100 {
            if let Some(dialog) = shared.dialog.as_mut() {
                dialog.busy = false;
                dialog.field_error(
                    1,
                    "A label of 1 to 100 characters, to recognise the key by.",
                );
            }
            return Vec::new();
        }
        let read_only = values.get(2).is_some_and(|v| v == "on");
        vec![cmd(Cmd::Create(NewAccessKey {
            kind,
            label,
            read_only,
        }))]
    }

    fn created(&mut self, shared: &mut Shared, result: RemoteResult<CreatedKey>) -> Vec<RootCmd> {
        let created = match result {
            Ok(created) => created,
            Err(error) => {
                let failed: RemoteResult<()> = Err(error);
                return shared.settle(Screen::AccessKeys, &Intent::CreateKey, &failed, String::new);
            }
        };
        let CreatedKey { key, secret } = created;
        let shown = shared.dialog_for(&Intent::CreateKey).is_some();
        let id = key.id.clone();
        self.table.list.insert(key);
        if !shown {
            shared.flash(
                Screen::AccessKeys,
                Tone::Warn,
                format!("Created {id}; its secret was not shown. Revoke it and create another."),
            );
            return Vec::new();
        }
        let body = vec![
            Line::plain(format!("Key ID      {id}")),
            Line::new("This is the only time the secret is shown.", Tone::Warn),
        ];
        let cmds = shared.open(Dialog::detail(
            Screen::AccessKeys,
            "Access key created",
            body,
            Some(secret),
        ));
        shared.flash(
            Screen::AccessKeys,
            Tone::Ok,
            format!("Created the key {id}."),
        );
        cmds
    }
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded {
            request,
            more,
            result,
        } => state
            .table
            .loaded(Screen::AccessKeys, request, more, result),
        Msg::Created(result) => state.created(shared, result),
        Msg::Revoked { id, result } => {
            let cmds = shared.settle(
                Screen::AccessKeys,
                &Intent::RevokeKey(id.clone()),
                &result,
                || format!("Revoked the key {id}."),
            );
            if result.is_ok() {
                state.table.list.remove(&id);
            }
            cmds
        }
    }
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.load(false)
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match self.table.on_action(shared, Screen::AccessKeys, &action) {
            Handled::Yes(cmds) => return cmds,
            Handled::More => return self.load(true),
            Handled::No => {}
        }
        match action {
            RootAction::Admin(Action::Reload) => self.load(false),
            RootAction::Admin(Action::Add) => shared.open(Dialog::form(
                Screen::AccessKeys,
                "New access key",
                Intent::CreateKey,
                vec![
                    Field::choice("Kind", KINDS).hint("Space: s3 or webdav"),
                    Field::text("Label", "").hint("such as laptop rclone"),
                    Field::toggle("Read-only", false),
                ],
            )),
            RootAction::Admin(Action::Remove) => self.revoke(shared),
            _ => Vec::new(),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        match intent {
            Intent::CreateKey => Self::create(shared, &values),
            Intent::RevokeKey(id) => vec![cmd(Cmd::Revoke(id))],
            Intent::Filter(_) => self.table.filtered(shared, &values),
            _ => Vec::new(),
        }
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
            Screen::AccessKeys,
            "your S3 and WebDAV keys · a creates, x revokes",
            "No access keys. Press a to create one.",
        )
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load { request, page } => {
            let more = page.is_some();
            Msg::Loaded {
                request,
                more,
                result: remote.list_keys(page).await,
            }
        }
        Cmd::Create(key) => Msg::Created(remote.create_key(key).await),
        Cmd::Revoke(id) => {
            let result = remote.revoke_key(id.clone()).await;
            Msg::Revoked { id, result }
        }
    }
}
