//! Admin → Buckets (K9): the S3 bucket aliases, each naming a folder. `a` adds one (a name and
//! the folder's ID, checked inline as the server checks them) and `x` deletes one after a
//! confirmation; clients using the alias then get `NoSuchBucket`.

use termite::Node;
use uuid::Uuid;

use super::kit::Shared;
use super::kit::dialog::{Dialog, Field, Intent, Line};
use super::kit::fmt::{short, stamp};
use super::kit::list::{Cell, Column, Row, column};
use super::kit::paged::{Handled, Paged};
use super::kit::style::Tone;
use super::{Action, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{BucketAlias, Page};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::Buckets.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::Add,
        "Add a bucket alias",
        &[&[Key::Char('a')]],
        HERE,
        needs::ADMIN_ROLE,
    ),
    screen_key(
        Action::Remove,
        "Delete the bucket alias",
        &[&[Key::Char('x')]],
        HERE,
        needs::ADMIN_ROLE,
    ),
];

const COLUMNS: &[Column] = &[
    column("Bucket", 24),
    column("Folder", 10),
    column("Created by", 12),
    column("Created", 12),
];

impl Row for BucketAlias {
    fn cells(&self) -> Vec<Cell> {
        vec![
            Cell::toned(&self.name, Tone::Strong),
            Cell::muted(short(&self.folder)),
            Cell::muted(&self.created_by),
            Cell::muted(stamp(self.created_at)),
        ]
    }

    fn id(&self) -> String {
        self.name.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub table: Paged<BucketAlias>,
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
        result: RemoteResult<Page<BucketAlias>>,
    },
    Created(RemoteResult<BucketAlias>),
    Deleted {
        name: String,
        result: RemoteResult<()>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load { request: u64, page: Option<String> },
    Create { name: String, folder: Uuid },
    Delete(String),
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Buckets(cmd))
}

/// The server's rule for an alias: 3 to 63 of `a-z`, `0-9` and `-`, not starting or ending
/// with `-` (an S3 bucket name).
pub fn check_name(name: &str) -> Result<(), &'static str> {
    let allowed = name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !(3..=63).contains(&name.len()) {
        return Err("3 to 63 characters.");
    }
    if !allowed || name.starts_with('-') || name.ends_with('-') {
        return Err("Lowercase letters, digits and inner hyphens only.");
    }
    Ok(())
}

impl State {
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let begun = self.table.begin(more);
        begun
            .map(|(request, page)| cmd(Cmd::Load { request, page }))
            .into_iter()
            .collect()
    }

    fn remove(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(alias) = self.table.list.selected() else {
            return Vec::new();
        };
        let body = vec![
            Line::plain(format!("Delete the bucket alias {}?", alias.name)),
            Line::new(
                "S3 clients using it get NoSuchBucket; the folder and its files stay.",
                Tone::Warn,
            ),
        ];
        shared.open(Dialog::confirm(
            Screen::Buckets,
            "Delete a bucket alias",
            Intent::DeleteAlias(alias.name.clone()),
            body,
        ))
    }

    fn create(shared: &mut Shared, values: &[String]) -> Vec<RootCmd> {
        let name = values.first().map_or("", |v| v.trim()).to_owned();
        let folder = values.get(1).map_or("", |v| v.trim());
        let problem = match (check_name(&name), folder.parse::<Uuid>()) {
            (Err(problem), _) => Some((0, problem)),
            (Ok(()), Err(_)) => Some((1, "The folder's ID, as Files shows it in the details.")),
            (Ok(()), Ok(folder)) => return vec![cmd(Cmd::Create { name, folder })],
        };
        if let (Some((field, problem)), Some(dialog)) = (problem, shared.dialog.as_mut()) {
            dialog.busy = false;
            dialog.field_error(field, problem);
        }
        Vec::new()
    }
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded {
            request,
            more,
            result,
        } => state.table.loaded(Screen::Buckets, request, more, result),
        Msg::Created(result) => {
            let name = result.as_ref().map(|a| a.name.clone()).unwrap_or_default();
            let cmds = shared.settle(Screen::Buckets, &Intent::CreateAlias, &result, || {
                format!("Added the bucket {name}.")
            });
            if let Ok(alias) = result {
                state.table.list.insert(alias);
            }
            cmds
        }
        Msg::Deleted { name, result } => {
            let cmds = shared.settle(
                Screen::Buckets,
                &Intent::DeleteAlias(name.clone()),
                &result,
                || format!("Deleted the bucket {name}."),
            );
            if result.is_ok() {
                state.table.list.remove(&name);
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
        match self.table.on_action(shared, Screen::Buckets, &action) {
            Handled::Yes(cmds) => return cmds,
            Handled::More => return self.load(true),
            Handled::No => {}
        }
        match action {
            RootAction::Admin(Action::Reload) => self.load(false),
            RootAction::Admin(Action::Add) => shared.open(Dialog::form(
                Screen::Buckets,
                "New bucket alias",
                Intent::CreateAlias,
                vec![
                    Field::text("Bucket name", "").hint("3-63 of a-z, 0-9 and -"),
                    Field::text("Folder ID", "").hint("the folder S3 clients see as the bucket"),
                ],
            )),
            RootAction::Admin(Action::Remove) => self.remove(shared),
            _ => Vec::new(),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        match intent {
            Intent::CreateAlias => Self::create(shared, &values),
            Intent::DeleteAlias(name) => vec![cmd(Cmd::Delete(name))],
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
            Screen::Buckets,
            "S3 bucket names for folders · a adds, x deletes",
            "No bucket aliases: S3 clients see none. Press a to add one.",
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
                result: remote.list_aliases(page).await,
            }
        }
        Cmd::Create { name, folder } => Msg::Created(remote.create_alias(name, folder).await),
        Cmd::Delete(name) => {
            let result = remote.delete_alias(name.clone()).await;
            Msg::Deleted { name, result }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_names_follow_the_bucket_rules() {
        assert!(check_name("team-photos").is_ok());
        for bad in ["ab", "Team", "-a-b", "a-b-", "a_b", &"a".repeat(64)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }
}
