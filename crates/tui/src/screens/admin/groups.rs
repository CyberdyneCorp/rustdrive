//! Admin → Groups (K9): the tenant's groups beside the selected group's members. `Tab` moves
//! between the two tables; `a` adds a group or a member and `x` deletes or removes one, after a
//! confirmation. Names are checked inline before sending; the server's refusals (a duplicate
//! name) show in the form, which keeps the input.

use termite::Node;
use uuid::Uuid;

use super::kit::dialog::{Dialog, Field, Intent, Line};
use super::kit::fmt::{self, stamp};
use super::kit::list::{Cell, Column, List, Moved, Row, column};
use super::kit::load::Load;
use super::kit::style::{self, Lines, Tone, span};
use super::kit::{ROWS, Shared, failure, top};
use super::{Action, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{Group, Member, Page};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::Groups.id()];

pub const BINDINGS: &[Binding] = &[
    screen_key(
        Action::SwitchPane,
        "Groups or members",
        &[&[Key::Tab]],
        HERE,
        needs::GROUPS,
    ),
    screen_key(
        Action::Add,
        "Add a group or member",
        &[&[Key::Char('a')]],
        HERE,
        needs::GROUPS,
    ),
    screen_key(
        Action::Remove,
        "Delete the group or remove the member",
        &[&[Key::Char('x')]],
        HERE,
        needs::GROUPS,
    ),
];

/// Both tables fit half of an 80-column terminal (the panes are side by side).
const GROUP_COLUMNS: &[Column] = &[
    column("Group", 12),
    column("Members", 7),
    column("By", 8),
    column("Created", 7),
];
const MEMBER_COLUMNS: &[Column] = &[
    column("Member", 16),
    column("Added by", 9),
    column("Added", 11),
];

impl Row for Group {
    fn cells(&self) -> Vec<Cell> {
        vec![
            Cell::toned(&self.name, Tone::Strong),
            Cell::number(self.members.to_string(), self.members),
            Cell::muted(&self.created_by),
            Cell::muted(fmt::day(self.created_at)),
        ]
    }

    fn id(&self) -> String {
        self.id.to_string()
    }
}

impl Row for Member {
    fn cells(&self) -> Vec<Cell> {
        vec![
            Cell::text(&self.subject),
            Cell::muted(&self.added_by),
            Cell::muted(stamp(self.added_at)),
        ]
    }

    fn id(&self) -> String {
        self.subject.clone()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pane {
    #[default]
    Groups,
    Members,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub groups: List<Group>,
    pub members: List<Member>,
    pub focus: Pane,
    pub load: Load,
    pub members_load: Load,
    /// The group whose members are shown.
    pub showing: Option<Uuid>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            groups: List::new(GROUP_COLUMNS),
            members: List::new(MEMBER_COLUMNS),
            focus: Pane::Groups,
            load: Load::default(),
            members_load: Load::default(),
            showing: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        more: bool,
        result: RemoteResult<Page<Group>>,
    },
    Members {
        request: u64,
        group: Uuid,
        more: bool,
        result: RemoteResult<Page<Member>>,
    },
    Created(RemoteResult<Group>),
    Deleted {
        group: Uuid,
        result: RemoteResult<()>,
    },
    Added {
        group: Uuid,
        result: RemoteResult<Member>,
    },
    Removed {
        group: Uuid,
        subject: String,
        result: RemoteResult<()>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load {
        request: u64,
        page: Option<String>,
    },
    Members {
        request: u64,
        group: Uuid,
        page: Option<String>,
    },
    Create(String),
    Delete(Uuid),
    Add {
        group: Uuid,
        subject: String,
    },
    Remove {
        group: Uuid,
        subject: String,
    },
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Groups(cmd))
}

impl State {
    fn load(&mut self, more: bool) -> Vec<RootCmd> {
        let page = if more { self.groups.next.clone() } else { None };
        let Some(request) = self.load.begin() else {
            return Vec::new();
        };
        vec![cmd(Cmd::Load { request, page })]
    }

    fn selected_group(&self) -> Option<&Group> {
        self.groups.selected()
    }

    /// Loads the members of the selected group when they are not the ones shown.
    fn follow(&mut self) -> Vec<RootCmd> {
        let Some(group) = self.selected_group().map(|g| g.id) else {
            self.showing = None;
            self.members.replace(Vec::new(), None);
            return Vec::new();
        };
        if self.showing == Some(group) {
            return Vec::new();
        }
        self.members.replace(Vec::new(), None);
        self.showing = Some(group);
        self.load_members(false)
    }

    /// The shown group's members (the first page, or the next). A request in flight for
    /// another group is not doubled: its reply is dropped and this one sent then.
    fn load_members(&mut self, more: bool) -> Vec<RootCmd> {
        let Some(group) = self.showing else {
            return Vec::new();
        };
        let Some(request) = self.members_load.begin() else {
            return Vec::new();
        };
        let page = if more {
            self.members.next.clone()
        } else {
            None
        };
        vec![cmd(Cmd::Members {
            request,
            group,
            page,
        })]
    }

    fn add(&self, shared: &mut Shared) -> Vec<RootCmd> {
        match (self.focus, self.selected_group()) {
            (Pane::Members, Some(group)) => shared.open(Dialog::form(
                Screen::Groups,
                &format!("Add a member to {}", group.name),
                Intent::AddMember(group.id),
                vec![Field::text("Subject", "").hint("the user's subject, such as bob")],
            )),
            _ => shared.open(Dialog::form(
                Screen::Groups,
                "New group",
                Intent::CreateGroup,
                vec![Field::text("Name", "").hint("1 to 100 characters, unique in the tenant")],
            )),
        }
    }

    fn remove(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let Some(group) = self.selected_group() else {
            return Vec::new();
        };
        if self.focus == Pane::Groups {
            let body = vec![
                Line::plain(format!("Delete the group {}?", group.name)),
                Line::new(
                    format!(
                        "Every grant made to it ends for its {} members.",
                        group.members
                    ),
                    Tone::Warn,
                ),
            ];
            return shared.open(Dialog::confirm(
                Screen::Groups,
                "Delete a group",
                Intent::DeleteGroup(group.id),
                body,
            ));
        }
        let Some(member) = self.members.selected() else {
            return Vec::new();
        };
        let body = vec![Line::plain(format!(
            "Remove {} from {}? Grants made to the group no longer reach them.",
            member.subject, group.name
        ))];
        shared.open(Dialog::confirm(
            Screen::Groups,
            "Remove a member",
            Intent::RemoveMember(group.id, member.subject.clone()),
            body,
        ))
    }

    fn filter(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let current = match self.focus {
            Pane::Groups => self.groups.filter.clone(),
            Pane::Members => self.members.filter.clone(),
        };
        shared.open(Dialog::form(
            Screen::Groups,
            "Filter",
            Intent::Filter(Screen::Groups),
            vec![Field::text("Contains", current).hint("empty: every row")],
        ))
    }

    fn list_action(&mut self, action: RootAction) -> Vec<RootCmd> {
        match self.focus {
            Pane::Groups => match self.groups.on_action(action) {
                Moved::LoadMore => {
                    let mut cmds = self.load(true);
                    cmds.extend(self.follow());
                    cmds
                }
                Moved::Moved => self.follow(),
                Moved::Ignored => Vec::new(),
            },
            Pane::Members => match self.members.on_action(action) {
                Moved::LoadMore => self.load_members(true),
                Moved::Moved | Moved::Ignored => Vec::new(),
            },
        }
    }

    fn loaded(&mut self, more: bool, result: RemoteResult<Page<Group>>) -> Vec<RootCmd> {
        match result {
            Ok(page) => {
                if more {
                    self.groups.append(page.rows, page.next);
                } else {
                    self.groups.replace(page.rows, page.next);
                }
                self.load.succeeded();
                self.showing = None;
                self.follow()
            }
            Err(error) => {
                self.load.failed(&error);
                failure(Screen::Groups, error)
            }
        }
    }

    fn members_loaded(
        &mut self,
        group: Uuid,
        more: bool,
        result: RemoteResult<Page<Member>>,
    ) -> Vec<RootCmd> {
        if self.showing != Some(group) {
            // Another group was selected meanwhile.
            return self.load_members(false);
        }
        match result {
            Ok(page) if more => {
                self.members.append(page.rows, page.next);
                self.members_load.succeeded();
                Vec::new()
            }
            Ok(page) => {
                self.members.replace(page.rows, page.next);
                self.members_load.succeeded();
                Vec::new()
            }
            Err(error) => {
                self.members_load.failed(&error);
                failure(Screen::Groups, error)
            }
        }
    }

    fn created(&mut self, shared: &mut Shared, result: RemoteResult<Group>) -> Vec<RootCmd> {
        let name = result.as_ref().map(|g| g.name.clone()).unwrap_or_default();
        let mut cmds = shared.settle(Screen::Groups, &Intent::CreateGroup, &result, || {
            format!("Created the group {name}.")
        });
        if let Ok(group) = result {
            self.groups.insert(group);
            self.focus = Pane::Groups;
            cmds.extend(self.follow());
        }
        cmds
    }

    fn deleted(
        &mut self,
        shared: &mut Shared,
        group: Uuid,
        result: &RemoteResult<()>,
    ) -> Vec<RootCmd> {
        let mut cmds = shared.settle(Screen::Groups, &Intent::DeleteGroup(group), result, || {
            "Deleted the group.".to_owned()
        });
        if result.is_ok() {
            self.groups.remove(&group.to_string());
            cmds.extend(self.follow());
        }
        cmds
    }

    fn added(
        &mut self,
        shared: &mut Shared,
        group: Uuid,
        result: RemoteResult<Member>,
    ) -> Vec<RootCmd> {
        let subject = result
            .as_ref()
            .map(|m| m.subject.clone())
            .unwrap_or_default();
        let name = self.group_name(group);
        let cmds = shared.settle(Screen::Groups, &Intent::AddMember(group), &result, || {
            format!("Added {subject} to {name}.")
        });
        if let Ok(member) = result {
            let new = !self
                .members
                .rows()
                .iter()
                .any(|m| m.subject == member.subject);
            if self.showing == Some(group) && new {
                self.members.insert(member);
                self.count(group, 1);
            }
        }
        cmds
    }

    fn removed(
        &mut self,
        shared: &mut Shared,
        group: Uuid,
        subject: &str,
        result: &RemoteResult<()>,
    ) -> Vec<RootCmd> {
        let name = self.group_name(group);
        let intent = Intent::RemoveMember(group, subject.to_owned());
        let cmds = shared.settle(Screen::Groups, &intent, result, || {
            format!("Removed {subject} from {name}.")
        });
        if result.is_ok() && self.showing == Some(group) {
            self.members.remove(subject);
            self.count(group, -1);
        }
        cmds
    }

    fn group_name(&self, group: Uuid) -> String {
        let found = self.groups.rows().iter().find(|g| g.id == group);
        found.map(|g| g.name.clone()).unwrap_or_default()
    }

    /// Moves a group's member count by `delta`, as the server's would.
    fn count(&mut self, group: Uuid, delta: i64) {
        let found = self.groups.rows().iter().find(|g| g.id == group).cloned();
        if let Some(mut row) = found {
            let count = i64::from(row.members) + delta;
            row.members = u32::try_from(count.max(0)).unwrap_or(0);
            self.groups.update(&group.to_string(), row);
        }
    }

    fn validate(shared: &mut Shared, value: &str, what: &str) -> bool {
        let problem = if value.is_empty() {
            Some(format!("Enter a {what}."))
        } else if value.chars().count() > 100 {
            Some(format!("A {what} has at most 100 characters."))
        } else if what == "subject" && value.contains(char::is_whitespace) {
            Some("A subject has no spaces.".to_owned())
        } else {
            None
        };
        let Some(problem) = problem else {
            return true;
        };
        if let Some(dialog) = shared.dialog.as_mut() {
            dialog.busy = false;
            dialog.field_error(0, problem);
        }
        false
    }
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded {
            request,
            more,
            result,
        } if state.load.accept(request) => state.loaded(more, result),
        Msg::Members {
            request,
            group,
            more,
            result,
        } if state.members_load.accept(request) => state.members_loaded(group, more, result),
        Msg::Loaded { .. } | Msg::Members { .. } => Vec::new(),
        Msg::Created(result) => state.created(shared, result),
        Msg::Deleted { group, result } => state.deleted(shared, group, &result),
        Msg::Added { group, result } => state.added(shared, group, result),
        Msg::Removed {
            group,
            subject,
            result,
        } => state.removed(shared, group, &subject, &result),
    }
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.load(false)
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        let RootAction::Admin(action) = action else {
            return self.list_action(action);
        };
        match action {
            Action::Reload => self.load(false),
            Action::SwitchPane => {
                self.focus = match self.focus {
                    Pane::Groups => Pane::Members,
                    Pane::Members => Pane::Groups,
                };
                Vec::new()
            }
            Action::Sort => {
                match self.focus {
                    Pane::Groups => self.groups.cycle_sort(),
                    Pane::Members => self.members.cycle_sort(),
                }
                self.follow()
            }
            Action::Filter => self.filter(shared),
            Action::Add => self.add(shared),
            Action::Remove => self.remove(shared),
            _ => Vec::new(),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        let value = values.into_iter().next().unwrap_or_default();
        match intent {
            Intent::CreateGroup if Self::validate(shared, &value, "name") => {
                vec![cmd(Cmd::Create(value))]
            }
            Intent::AddMember(group) if Self::validate(shared, &value, "subject") => {
                vec![cmd(Cmd::Add {
                    group,
                    subject: value,
                })]
            }
            Intent::DeleteGroup(group) => vec![cmd(Cmd::Delete(group))],
            Intent::RemoveMember(group, subject) => vec![cmd(Cmd::Remove { group, subject })],
            Intent::Filter(_) => {
                match self.focus {
                    Pane::Groups => self.groups.set_filter(&value),
                    Pane::Members => self.members.set_filter(&value),
                }
                let mut cmds = shared.close();
                cmds.extend(self.follow());
                cmds
            }
            _ => Vec::new(),
        }
    }

    fn interrupted(&mut self) {
        self.load.interrupted();
        self.members_load.interrupted();
    }

    fn forget(&mut self) {
        let mut fresh = Self::default();
        fresh.load.request = self.load.request + 1;
        fresh.members_load.request = self.members_load.request + 1;
        *self = fresh;
    }

    fn view(&self, shared: &Shared) -> Node {
        let base = Screen::Groups.key_base();
        let mut out = Lines::new(base);
        let count = self.groups.rows().len();
        top(
            &mut out,
            shared,
            Screen::Groups,
            &format!("{count} groups · Tab switches tables"),
            &self.load,
        );
        let members_title = match self.selected_group() {
            Some(group) => format!("Members of {}", group.name),
            None => "Members".to_owned(),
        };
        let left = pane(
            base + 50_000,
            "Groups",
            &self.groups,
            self.focus == Pane::Groups,
            "No groups yet: press a to add one.",
        );
        let right = pane(
            base + 60_000,
            &members_title,
            &self.members,
            self.focus == Pane::Members,
            "No members: press Tab, then a to add one.",
        );
        out.node(|key| Node::row(key, vec![left, right]));
        out.column()
    }
}

fn pane<R: Row>(key: u64, title: &str, list: &List<R>, focused: bool, empty: &str) -> Node {
    let mut out = Lines::new(key);
    let tone = if focused { Tone::Accent } else { Tone::Muted };
    let marker = if focused { "▸ " } else { "  " };
    out.spans(vec![span(format!("{marker}{title}"), tone)]);
    // The two panes split the page in halves.
    out.node(|k| match style::width() {
        Some(page) => style::with_width(page / 2, || list.view(k, ROWS - 1, focused)),
        None => list.view(k, ROWS - 1, focused),
    });
    if list.is_empty() {
        out.text(empty, Tone::Muted);
    } else {
        out.text(list.status(), Tone::Muted);
    }
    out.column()
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load { request, page } => {
            let more = page.is_some();
            Msg::Loaded {
                request,
                more,
                result: remote.list_groups(page).await,
            }
        }
        Cmd::Members {
            request,
            group,
            page,
        } => Msg::Members {
            request,
            group,
            more: page.is_some(),
            result: remote.list_members(group, page).await,
        },
        Cmd::Create(name) => Msg::Created(remote.create_group(name).await),
        Cmd::Delete(group) => Msg::Deleted {
            group,
            result: remote.delete_group(group).await,
        },
        Cmd::Add { group, subject } => Msg::Added {
            group,
            result: remote.add_member(group, subject).await,
        },
        Cmd::Remove { group, subject } => {
            let result = remote.remove_member(group, subject.clone()).await;
            Msg::Removed {
                group,
                subject,
                result,
            }
        }
    }
}
