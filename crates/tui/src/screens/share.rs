//! The share modal (task 3.4): a node's grants, share links and (on folders) file requests,
//! and one form to change them: add or remove a user, group or org grant, create or revoke a
//! link (role, expiry, password, download cap), create or close a file request.
//!
//! `Tab` and `Shift+Tab` move between rows, `Space` changes a choice (the first row picks the
//! form), characters type into text fields and `Enter` submits. Server errors, such as a denied
//! share, are shown inline under the form and the form keeps what was typed; nothing changes
//! on the server. A created link or request shows its URL once, and `Enter` copies it.

use termite::Node;
use time::OffsetDateTime;
use time::macros::format_description;
use uuid::Uuid;

use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::remote::{
    FileRequestRow, Grant, GrantRole, LinkRole, NewFileRequest, NewGrant, NewLink, Remote,
    RemoteError, RemoteResult, Secret, ShareLink, SubjectKind,
};
use crate::screens::{ScreenId, Target};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The node the modal is open on.
    pub target: Option<Target>,
    /// The latest request. Only its reply is applied: a reply for a node closed since is stale.
    pub request: Request,
    pub loading: bool,
    /// A change is on its way to the server.
    pub busy: bool,
    pub grants: Vec<Grant>,
    pub links: Vec<ShareLink>,
    /// Folders only.
    pub requests: Vec<FileRequestRow>,
    pub form: Form,
    /// The link or file request just created; its URL is shown only now.
    pub created: Option<Created>,
    /// The last error, shown inline under the form: the server's, or a field the form refused.
    pub error: Option<String>,
}

/// Numbers the modal's requests, so a late reply is recognised.
pub type Request = u64;

impl State {
    /// Clears the modal for a new session. The request counter moves on, so a reply to the
    /// old session's request never matches a request of the next one.
    pub fn forget(&mut self) {
        *self = Self {
            request: self.request + 1,
            ..Self::default()
        };
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    /// `Link` or `File request`.
    pub what: &'static str,
    pub url: String,
    /// The URL went to the clipboard.
    pub copied: bool,
}

/// What the form does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FormAction {
    #[default]
    AddGrant,
    RemoveGrant,
    CreateLink,
    RevokeLink,
    CreateRequest,
    CloseRequest,
}

impl FormAction {
    pub const ALL: [Self; 6] = [
        Self::AddGrant,
        Self::RemoveGrant,
        Self::CreateLink,
        Self::RevokeLink,
        Self::CreateRequest,
        Self::CloseRequest,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AddGrant => "Add a person, group or org",
            Self::RemoveGrant => "Remove a grant",
            Self::CreateLink => "Create a share link",
            Self::RevokeLink => "Revoke a share link",
            Self::CreateRequest => "Create a file request",
            Self::CloseRequest => "Close a file request",
        }
    }

    /// File requests exist on folders only.
    fn offered_on(self, is_folder: bool) -> bool {
        is_folder || !matches!(self, Self::CreateRequest | Self::CloseRequest)
    }
}

/// The form: its action (row 0) and the action's fields (rows 1 and on).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Form {
    pub action: FormAction,
    pub fields: Vec<Field>,
    /// The focused row: 0 is the action.
    pub focus: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub label: &'static str,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Text(String),
    /// Typed like text, shown masked.
    Secret(Secret),
    /// `Space` moves to the next option; an empty list has nothing to pick.
    Choice {
        options: Vec<String>,
        selected: usize,
    },
}

impl Form {
    fn text(&self, row: usize) -> &str {
        match self.fields.get(row).map(|f| &f.value) {
            Some(Value::Text(text)) => text.trim(),
            Some(Value::Secret(secret)) => secret.expose(),
            _ => "",
        }
    }

    fn selected(&self, row: usize) -> usize {
        match self.fields.get(row).map(|f| &f.value) {
            Some(Value::Choice { selected, .. }) => *selected,
            _ => 0,
        }
    }

    /// The field under the focus, if the focus is not on the action row.
    fn focused_field(&mut self) -> Option<&mut Field> {
        let row = self.focus.checked_sub(1)?;
        self.fields.get_mut(row)
    }
}

/// A change the form sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    AddGrant(NewGrant),
    RemoveGrant(Uuid),
    CreateLink(NewLink),
    RevokeLink(Uuid),
    CreateRequest(NewFileRequest),
    CloseRequest(Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    Failed(RemoteError),
    /// Sent by the root when the modal opens on `Target`.
    Open(Target),
    /// The answer to `request`, applied only if it is still the latest one.
    Reply {
        request: Request,
        reply: Reply,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Loaded {
        grants: Vec<Grant>,
        links: Vec<ShareLink>,
        requests: Vec<FileRequestRow>,
    },
    /// The change was made; a created link or request carries its URL.
    Applied(Option<Created>),
    Failed(RemoteError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load {
        request: Request,
        target: Target,
    },
    Apply {
        request: Request,
        target: Target,
        change: Change,
    },
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Open(target) => open(state, target),
        Msg::Action(action) => on_action(state, action),
        Msg::Failed(error) => {
            state.loading = false;
            state.busy = false;
            state.error = Some(error.to_string());
            Vec::new()
        }
        Msg::Reply { request, reply } if request == state.request => on_reply(state, reply),
        Msg::Reply { .. } => Vec::new(),
    }
}

fn open(state: &mut State, target: Target) -> Vec<RootCmd> {
    *state = State {
        request: state.request,
        ..State::default()
    };
    state.target = Some(target);
    state.form.fields = fields(state, FormAction::AddGrant);
    load(state)
}

fn load(state: &mut State) -> Vec<RootCmd> {
    let Some(target) = state.target.clone() else {
        return Vec::new();
    };
    state.request += 1;
    state.loading = true;
    vec![RootCmd::Share(Cmd::Load {
        request: state.request,
        target,
    })]
}

fn on_reply(state: &mut State, reply: Reply) -> Vec<RootCmd> {
    match reply {
        Reply::Loaded {
            grants,
            links,
            requests,
        } => {
            state.loading = false;
            state.grants = grants;
            state.links = links;
            state.requests = requests;
            reset_form(state, state.form.action);
            Vec::new()
        }
        Reply::Applied(created) => {
            state.busy = false;
            state.created = created;
            load(state)
        }
        // The root shows it and hands it back as `Msg::Failed`.
        Reply::Failed(error) => vec![RootCmd::Fail {
            screen: ScreenId::Share,
            error,
        }],
    }
}

fn on_action(state: &mut State, action: Action) -> Vec<RootCmd> {
    match action {
        Action::Submit => return submit(state),
        Action::NextField => move_focus(state, 1),
        Action::PreviousField => move_focus(state, state.form.fields.len()),
        Action::Type(c) if state.created.is_none() => type_char(state, c),
        Action::Erase if state.created.is_none() => erase(state),
        _ => {}
    }
    Vec::new()
}

/// Moves the focus `step` rows down, wrapping; leaves a shown URL for the form.
fn move_focus(state: &mut State, step: usize) {
    if state.created.take().is_some() {
        return;
    }
    let rows = state.form.fields.len() + 1;
    state.form.focus = (state.form.focus + step) % rows;
}

fn type_char(state: &mut State, c: char) {
    state.error = None;
    if state.form.focus == 0 {
        if c == ' ' {
            next_action(state);
        }
        return;
    }
    let Some(field) = state.form.focused_field() else {
        return;
    };
    match &mut field.value {
        Value::Text(text) => text.push(c),
        Value::Secret(secret) => secret.push(c),
        Value::Choice { options, selected } if c == ' ' && !options.is_empty() => {
            *selected = (*selected + 1) % options.len();
        }
        Value::Choice { .. } => {}
    }
}

fn erase(state: &mut State) {
    state.error = None;
    let Some(field) = state.form.focused_field() else {
        return;
    };
    match &mut field.value {
        Value::Text(text) => {
            text.pop();
        }
        Value::Secret(secret) => secret.pop(),
        Value::Choice { .. } => {}
    }
}

/// Switches the form to the next action offered on this node.
fn next_action(state: &mut State) {
    let is_folder = state.target.as_ref().is_some_and(|t| t.is_folder);
    let offered: Vec<_> = FormAction::ALL
        .into_iter()
        .filter(|a| a.offered_on(is_folder))
        .collect();
    let at = offered.iter().position(|a| *a == state.form.action);
    let next = offered[at.map_or(0, |i| (i + 1) % offered.len())];
    reset_form(state, next);
}

/// Empties the form for `action`, keeping the focus on the same row when it still exists.
fn reset_form(state: &mut State, action: FormAction) {
    let fields = fields(state, action);
    let focus = state.form.focus.min(fields.len());
    state.form = Form {
        action,
        fields,
        focus,
    };
}

fn submit(state: &mut State) -> Vec<RootCmd> {
    if let Some(created) = &mut state.created {
        created.copied = true;
        return vec![RootCmd::Copy(created.url.clone())];
    }
    let Some(target) = state.target.clone() else {
        return Vec::new();
    };
    if state.busy || state.loading {
        return Vec::new();
    }
    match change(state) {
        Ok(change) => {
            state.error = None;
            state.busy = true;
            state.request += 1;
            vec![RootCmd::Share(Cmd::Apply {
                request: state.request,
                target,
                change,
            })]
        }
        Err(problem) => {
            state.error = Some(problem);
            Vec::new()
        }
    }
}

/// The longest expiry the forms accept, 100 years: far below the dates `time` can represent.
pub const MAX_EXPIRY_DAYS: u32 = 36_500;

const SUBJECT_KINDS: [SubjectKind; 3] = [SubjectKind::User, SubjectKind::Group, SubjectKind::Org];
const GRANT_ROLES: [GrantRole; 4] = [
    GrantRole::Viewer,
    GrantRole::Commenter,
    GrantRole::Editor,
    GrantRole::Owner,
];
const LINK_ROLES: [LinkRole; 3] = [LinkRole::View, LinkRole::Comment, LinkRole::Edit];

/// The fields of `action`; the pickers list what the node has.
fn fields(state: &State, action: FormAction) -> Vec<Field> {
    match action {
        FormAction::AddGrant => vec![
            choice("Subject type", SUBJECT_KINDS.map(subject_kind_name)),
            text("Subject"),
            choice("Role", GRANT_ROLES.map(grant_role_name)),
        ],
        FormAction::RemoveGrant => vec![choice("Grant", direct(state).map(grant_row))],
        FormAction::CreateLink => vec![
            choice("Role", LINK_ROLES.map(link_role_name)),
            text("Expires in days"),
            Field {
                label: "Password",
                value: Value::Secret(Secret::default()),
            },
            text("Download cap"),
        ],
        FormAction::RevokeLink => vec![choice("Link", active(state).map(link_row))],
        FormAction::CreateRequest => vec![text("Title"), text("Expires in days")],
        FormAction::CloseRequest => vec![choice("Request", open_requests(state).map(request_row))],
    }
}

fn text(label: &'static str) -> Field {
    Field {
        label,
        value: Value::Text(String::new()),
    }
}

fn choice<S: Into<String>>(label: &'static str, options: impl IntoIterator<Item = S>) -> Field {
    Field {
        label,
        value: Value::Choice {
            options: options.into_iter().map(Into::into).collect(),
            selected: 0,
        },
    }
}

/// The grants the form can remove: direct ones.
fn direct(state: &State) -> impl Iterator<Item = &Grant> {
    state.grants.iter().filter(|g| !g.inherited)
}

fn active(state: &State) -> impl Iterator<Item = &ShareLink> {
    state.links.iter().filter(|l| !l.revoked)
}

fn open_requests(state: &State) -> impl Iterator<Item = &FileRequestRow> {
    state.requests.iter().filter(|r| !r.closed)
}

/// The change the form describes, or why it cannot be sent.
fn change(state: &State) -> Result<Change, String> {
    let form = &state.form;
    let pick = form.selected(0);
    match form.action {
        FormAction::AddGrant => new_grant(form).map(Change::AddGrant),
        FormAction::RemoveGrant => {
            picked(direct(state), pick, "grant to remove").map(|g| Change::RemoveGrant(g.id))
        }
        FormAction::CreateLink => new_link(form).map(Change::CreateLink),
        FormAction::RevokeLink => {
            picked(active(state), pick, "link to revoke").map(|l| Change::RevokeLink(l.id))
        }
        FormAction::CreateRequest => new_request(form).map(Change::CreateRequest),
        FormAction::CloseRequest => picked(open_requests(state), pick, "file request to close")
            .map(|r| Change::CloseRequest(r.id)),
    }
}

fn picked<'a, T: 'a>(
    mut items: impl Iterator<Item = &'a T>,
    index: usize,
    what: &str,
) -> Result<&'a T, String> {
    items
        .nth(index)
        .ok_or_else(|| format!("There is no {what}."))
}

fn new_grant(form: &Form) -> Result<NewGrant, String> {
    let subject = form.text(1);
    if subject.is_empty() {
        return Err("Subject is required.".to_owned());
    }
    Ok(NewGrant {
        subject_kind: SUBJECT_KINDS[form.selected(0)],
        subject: subject.to_owned(),
        role: GRANT_ROLES[form.selected(2)],
    })
}

fn new_link(form: &Form) -> Result<NewLink, String> {
    let password = form.text(2);
    Ok(NewLink {
        role: LINK_ROLES[form.selected(0)],
        expires_in_days: expiry_days(form.text(1))?,
        password: (!password.is_empty()).then(|| Secret::new(password)),
        max_downloads: whole_number(form.text(3), "Download cap")?,
    })
}

fn new_request(form: &Form) -> Result<NewFileRequest, String> {
    let title = form.text(0);
    if title.is_empty() {
        return Err("Title is required.".to_owned());
    }
    Ok(NewFileRequest {
        title: title.to_owned(),
        expires_in_days: expiry_days(form.text(1))?,
    })
}

/// An optional expiry in days, at most [`MAX_EXPIRY_DAYS`]. The server may allow less
/// (`links.max_expiry_days`) and says so inline.
fn expiry_days(text: &str) -> Result<Option<u32>, String> {
    match whole_number(text, "Expires in days")? {
        Some(days) if days > MAX_EXPIRY_DAYS => Err(format!(
            "Expires in days must be at most {MAX_EXPIRY_DAYS}."
        )),
        days => Ok(days),
    }
}

/// An optional count: empty is `None`, anything else a whole number above 0.
fn whole_number(text: &str, label: &str) -> Result<Option<u32>, String> {
    if text.is_empty() {
        return Ok(None);
    }
    match text.parse::<u32>() {
        Ok(n) if n > 0 => Ok(Some(n)),
        _ => Err(format!("{label} must be a whole number above 0.")),
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let (request, result) = match cmd {
        Cmd::Load { request, target } => (request, lists(remote, &target).await),
        Cmd::Apply {
            request,
            target,
            change,
        } => (request, apply(remote, target.id, change).await),
    };
    let reply = result.unwrap_or_else(Reply::Failed);
    RootMsg::Share(Msg::Reply { request, reply })
}

async fn lists(remote: &dyn Remote, target: &Target) -> RemoteResult<Reply> {
    let grants = remote.list_grants(target.id).await?;
    let links = remote.list_links(target.id).await?;
    let requests = if target.is_folder {
        remote.list_file_requests(target.id).await?
    } else {
        Vec::new()
    };
    Ok(Reply::Loaded {
        grants,
        links,
        requests,
    })
}

async fn apply(remote: &dyn Remote, node: Uuid, change: Change) -> RemoteResult<Reply> {
    let created = match change {
        Change::AddGrant(grant) => remote.add_grant(node, grant).await.map(|_| None)?,
        Change::RemoveGrant(grant) => remote.remove_grant(node, grant).await.map(|()| None)?,
        Change::CreateLink(link) => {
            let created = remote.create_link(node, link).await?;
            Some(fresh("Link", created.url))
        }
        Change::RevokeLink(link) => remote.revoke_link(link).await.map(|()| None)?,
        Change::CreateRequest(request) => {
            let created = remote.create_file_request(node, request).await?;
            Some(fresh("File request", created.url))
        }
        Change::CloseRequest(request) => remote.close_file_request(request).await.map(|()| None)?,
    };
    Ok(Reply::Applied(created))
}

fn fresh(what: &'static str, url: String) -> Created {
    Created {
        what,
        url,
        copied: false,
    }
}

pub fn view(state: &State) -> Node {
    let mut lines = Lines::new(ScreenId::Share.key_base());
    let name = state.target.as_ref().map_or("", |t| t.name.as_str());
    lines.label(format!("Share: {name}"));
    if state.loading {
        lines.label("Loading...");
        return lines.into_column();
    }
    list_rows(&mut lines, state);
    match &state.created {
        Some(created) => created_rows(&mut lines, created),
        None => form_rows(&mut lines, state),
    }
    if let Some(error) = &state.error {
        lines.error(format!("Error: {error}"));
    }
    lines.into_column()
}

fn list_rows(lines: &mut Lines, state: &State) {
    lines.label("People and groups");
    section(lines, state.grants.iter().map(grant_row));
    lines.label("Links");
    section(lines, state.links.iter().map(link_row));
    if state.target.as_ref().is_some_and(|t| t.is_folder) {
        lines.label("File requests");
        section(lines, state.requests.iter().map(request_row));
    }
}

fn section(lines: &mut Lines, rows: impl Iterator<Item = String>) {
    let before = lines.len();
    for row in rows {
        lines.label(format!("  {row}"));
    }
    if lines.len() == before {
        lines.label("  (none)");
    }
}

fn created_rows(lines: &mut Lines, created: &Created) {
    let row = format!("{} created: {}", created.what, created.url);
    lines.node(|key| crate::ui::linkified(key, &row));
    lines.label("Enter copies the URL | Tab returns to the form");
    if created.copied {
        lines.label("Copied to the clipboard.");
    }
}

fn form_rows(lines: &mut Lines, state: &State) {
    let form = &state.form;
    let marker = |row: usize| if form.focus == row { ">" } else { " " };
    lines.label(format!(
        "{} {:<16} {}",
        marker(0),
        "Action",
        form.action.label()
    ));
    for (index, field) in form.fields.iter().enumerate() {
        let focused = form.focus == index + 1;
        let value = field_value(&field.value, focused);
        lines.label(format!("{} {:<16} {value}", marker(index + 1), field.label));
    }
    let hint = if state.busy {
        "Saving..."
    } else {
        "Enter submits | Tab next field | Space changes a choice"
    };
    lines.label(hint);
}

fn field_value(value: &Value, focused: bool) -> String {
    let cursor = if focused { "_" } else { "" };
    match value {
        Value::Text(text) => format!("{text}{cursor}"),
        Value::Secret(secret) => format!("{}{cursor}", "*".repeat(secret.chars())),
        Value::Choice { options, selected } => options
            .get(*selected)
            .cloned()
            .unwrap_or_else(|| "(none)".to_owned()),
    }
}

fn grant_row(grant: &Grant) -> String {
    let inherited = if grant.inherited { "  (inherited)" } else { "" };
    format!(
        "{} {}  {}{inherited}",
        subject_kind_name(grant.subject_kind),
        grant.subject,
        grant_role_name(grant.role)
    )
}

fn link_row(link: &ShareLink) -> String {
    let mut parts = vec![link_role_name(link.role).to_owned()];
    if let Some(expires) = link.expires_at {
        parts.push(format!("expires {}", date(expires)));
    }
    if link.has_password {
        parts.push("password".to_owned());
    }
    parts.push(match link.max_downloads {
        Some(cap) => format!("{}/{cap} downloads", link.downloads),
        None => format!("{} downloads", link.downloads),
    });
    if link.revoked {
        parts.push("revoked".to_owned());
    }
    parts.join("  ")
}

fn request_row(request: &FileRequestRow) -> String {
    let status = if request.closed { "closed" } else { "open" };
    let expires = request
        .expires_at
        .map(|at| format!("  expires {}", date(at)))
        .unwrap_or_default();
    format!(
        "{}  {status}  {} uploads{expires}",
        request.title, request.uploads
    )
}

fn date(at: OffsetDateTime) -> String {
    at.format(format_description!("[year]-[month]-[day]"))
        .unwrap_or_default()
}

fn subject_kind_name(kind: SubjectKind) -> &'static str {
    match kind {
        SubjectKind::User => "user",
        SubjectKind::Group => "group",
        SubjectKind::Org => "org",
    }
}

fn grant_role_name(role: GrantRole) -> &'static str {
    match role {
        GrantRole::Viewer => "viewer",
        GrantRole::Commenter => "commenter",
        GrantRole::Editor => "editor",
        GrantRole::Owner => "owner",
    }
}

fn link_role_name(role: LinkRole) -> &'static str {
    match role {
        LinkRole::View => "view",
        LinkRole::Comment => "comment",
        LinkRole::Edit => "edit",
    }
}

/// The modal's rows, each with the next node key of this screen.
struct Lines {
    base: u64,
    rows: Vec<Node>,
}

impl Lines {
    fn new(base: u64) -> Self {
        Self {
            base,
            rows: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.rows.len()
    }

    fn label(&mut self, text: impl Into<String>) {
        let key = self.next_key();
        self.rows.push(Node::label(key, text));
    }

    fn node(&mut self, build: impl FnOnce(u64) -> Node) {
        let key = self.next_key();
        self.rows.push(build(key));
    }

    fn error(&mut self, text: impl Into<String>) {
        let key = self.next_key();
        self.rows.push(Node::label(key, text).class("error"));
    }

    fn next_key(&self) -> u64 {
        self.base + 1 + self.rows.len() as u64
    }

    fn into_column(self) -> Node {
        Node::column(self.base, self.rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(is_folder: bool) -> Target {
        Target {
            id: Uuid::from_u128(7),
            name: "report.pdf".into(),
            is_folder,
        }
    }

    fn grant(n: u128, inherited: bool) -> Grant {
        Grant {
            id: Uuid::from_u128(n),
            subject_kind: SubjectKind::User,
            subject: format!("user{n}"),
            role: GrantRole::Viewer,
            inherited,
        }
    }

    /// The modal open on a file whose lists have loaded.
    fn opened(grants: Vec<Grant>) -> State {
        let mut state = State::default();
        update(&mut state, Msg::Open(target(false)));
        let request = state.request;
        update(
            &mut state,
            Msg::Reply {
                request,
                reply: Reply::Loaded {
                    grants,
                    links: Vec::new(),
                    requests: Vec::new(),
                },
            },
        );
        state
    }

    fn act(state: &mut State, action: Action) -> Vec<RootCmd> {
        update(state, Msg::Action(action))
    }

    fn type_text(state: &mut State, text: &str) {
        for c in text.chars() {
            act(state, Action::Type(c));
        }
    }

    fn applied(cmds: &[RootCmd]) -> (Request, Change) {
        let [
            RootCmd::Share(Cmd::Apply {
                request, change, ..
            }),
        ] = cmds
        else {
            panic!("expected one change, got {cmds:?}");
        };
        (*request, change.clone())
    }

    #[test]
    fn opening_loads_the_lists_of_the_node() {
        let mut state = State::default();
        let cmds = update(&mut state, Msg::Open(target(true)));
        assert_eq!(
            cmds,
            vec![RootCmd::Share(Cmd::Load {
                request: 1,
                target: target(true)
            })]
        );
        assert!(state.loading);
        assert_eq!(state.form.action, FormAction::AddGrant);
    }

    #[test]
    fn the_grant_form_sends_what_was_typed_and_picked() {
        let mut state = opened(Vec::new());
        act(&mut state, Action::NextField);
        act(&mut state, Action::Type(' '));
        act(&mut state, Action::NextField);
        type_text(&mut state, "eng");
        act(&mut state, Action::NextField);
        type_text(&mut state, "  ");
        let (_, change) = applied(&act(&mut state, Action::Submit));
        assert_eq!(
            change,
            Change::AddGrant(NewGrant {
                subject_kind: SubjectKind::Group,
                subject: "eng".into(),
                role: GrantRole::Editor,
            })
        );
        assert!(state.busy);
        assert_eq!(act(&mut state, Action::Submit), [], "one change at a time");
    }

    #[test]
    fn a_form_missing_a_field_is_refused_inline_without_a_request() {
        let mut state = opened(Vec::new());
        assert_eq!(act(&mut state, Action::Submit), []);
        assert_eq!(state.error.as_deref(), Some("Subject is required."));
        act(&mut state, Action::NextField);
        act(&mut state, Action::NextField);
        act(&mut state, Action::Type('x'));
        assert_eq!(state.error, None, "typing clears the error");
    }

    #[test]
    fn the_link_form_takes_role_expiry_password_and_cap() {
        let mut state = opened(Vec::new());
        act(&mut state, Action::Type(' '));
        act(&mut state, Action::Type(' '));
        assert_eq!(state.form.action, FormAction::CreateLink);
        act(&mut state, Action::NextField);
        act(&mut state, Action::NextField);
        type_text(&mut state, "7");
        act(&mut state, Action::NextField);
        type_text(&mut state, "s3cret!");
        act(&mut state, Action::Erase);
        let (_, change) = applied(&act(&mut state, Action::Submit));
        assert_eq!(
            change,
            Change::CreateLink(NewLink {
                role: LinkRole::View,
                expires_in_days: Some(7),
                password: Some(Secret::new("s3cret")),
                max_downloads: None,
            })
        );
        assert!(!format!("{change:?}").contains("s3cret"), "{change:?}");
    }

    #[test]
    fn counts_must_be_whole_numbers_above_zero() {
        assert_eq!(whole_number("", "Cap"), Ok(None));
        assert_eq!(whole_number("10", "Cap"), Ok(Some(10)));
        for bad in ["0", "-1", "1.5", "ten"] {
            assert_eq!(
                whole_number(bad, "Cap"),
                Err("Cap must be a whole number above 0.".to_owned())
            );
        }
    }

    #[test]
    fn expiries_are_bounded_so_the_date_stays_representable() {
        assert_eq!(expiry_days(""), Ok(None));
        assert_eq!(expiry_days("36500"), Ok(Some(MAX_EXPIRY_DAYS)));
        for too_far in ["36501", "4000000"] {
            assert_eq!(
                expiry_days(too_far),
                Err("Expires in days must be at most 36500.".to_owned())
            );
        }
        assert_eq!(
            expiry_days("0"),
            Err("Expires in days must be a whole number above 0.".to_owned())
        );
    }

    #[test]
    fn a_created_link_shows_its_url_and_enter_copies_it() {
        let mut state = opened(Vec::new());
        state.busy = true;
        state.request += 1;
        let created = fresh("Link", "https://drive.example/s/abc".into());
        let request = state.request;
        let reload = update(
            &mut state,
            Msg::Reply {
                request,
                reply: Reply::Applied(Some(created)),
            },
        );
        assert!(matches!(
            reload.as_slice(),
            [RootCmd::Share(Cmd::Load { .. })]
        ));
        assert_eq!(
            act(&mut state, Action::Submit),
            vec![RootCmd::Copy("https://drive.example/s/abc".into())]
        );
        assert!(state.created.as_ref().is_some_and(|c| c.copied));
        act(&mut state, Action::NextField);
        assert_eq!(state.created, None, "Tab returns to the form");
    }

    #[test]
    fn a_denied_change_keeps_the_form_and_shows_the_error_inline() {
        let mut state = opened(Vec::new());
        act(&mut state, Action::NextField);
        act(&mut state, Action::NextField);
        type_text(&mut state, "bob");
        let (request, _) = applied(&act(&mut state, Action::Submit));
        let denied = RemoteError::Forbidden {
            message: "you cannot share this".into(),
        };
        let reply = Msg::Reply {
            request,
            reply: Reply::Failed(denied.clone()),
        };
        assert_eq!(
            update(&mut state, reply),
            vec![RootCmd::Fail {
                screen: ScreenId::Share,
                error: denied.clone(),
            }]
        );
        update(&mut state, Msg::Failed(denied));
        assert!(!state.busy);
        assert_eq!(
            state.error.as_deref(),
            Some("permission denied: you cannot share this")
        );
        assert_eq!(state.form.text(1), "bob");
        assert_eq!(state.grants, []);
    }

    #[test]
    fn pickers_offer_only_what_can_be_removed() {
        let mut state = opened(vec![grant(1, true), grant(2, false)]);
        act(&mut state, Action::Type(' '));
        assert_eq!(state.form.action, FormAction::RemoveGrant);
        let Value::Choice { options, .. } = &state.form.fields[0].value else {
            panic!("a picker");
        };
        assert_eq!(options, &["user user2  viewer".to_owned()]);
        let (_, change) = applied(&act(&mut state, Action::Submit));
        assert_eq!(change, Change::RemoveGrant(Uuid::from_u128(2)));
    }

    #[test]
    fn an_empty_picker_refuses_to_submit() {
        let mut state = opened(Vec::new());
        for _ in 0..3 {
            act(&mut state, Action::Type(' '));
        }
        assert_eq!(state.form.action, FormAction::RevokeLink);
        assert_eq!(act(&mut state, Action::Submit), []);
        assert_eq!(state.error.as_deref(), Some("There is no link to revoke."));
    }

    #[test]
    fn file_requests_are_offered_on_folders_only() {
        let mut file = opened(Vec::new());
        let mut seen = Vec::new();
        for _ in 0..FormAction::ALL.len() {
            seen.push(file.form.action);
            act(&mut file, Action::Type(' '));
        }
        assert!(!seen.contains(&FormAction::CreateRequest));
        let mut folder = State::default();
        update(&mut folder, Msg::Open(target(true)));
        for _ in 0..4 {
            act(&mut folder, Action::Type(' '));
        }
        assert_eq!(folder.form.action, FormAction::CreateRequest);
        act(&mut folder, Action::NextField);
        type_text(&mut folder, "Receipts");
        folder.loading = false;
        let (_, change) = applied(&act(&mut folder, Action::Submit));
        assert_eq!(
            change,
            Change::CreateRequest(NewFileRequest {
                title: "Receipts".into(),
                expires_in_days: None,
            })
        );
    }

    #[test]
    fn a_reply_for_an_earlier_request_is_dropped() {
        let mut state = State::default();
        update(&mut state, Msg::Open(target(false)));
        update(&mut state, Msg::Open(target(true)));
        let late = Msg::Reply {
            request: 1,
            reply: Reply::Loaded {
                grants: vec![grant(1, false)],
                links: Vec::new(),
                requests: Vec::new(),
            },
        };
        assert_eq!(update(&mut state, late), []);
        assert!(state.loading);
        assert_eq!(state.grants, []);
    }

    #[test]
    fn rows_describe_grants_links_and_requests() {
        assert_eq!(
            grant_row(&grant(3, true)),
            "user user3  viewer  (inherited)"
        );
        let link = ShareLink {
            id: Uuid::nil(),
            role: LinkRole::Edit,
            expires_at: Some(OffsetDateTime::UNIX_EPOCH),
            has_password: true,
            max_downloads: Some(5),
            downloads: 2,
            revoked: true,
        };
        assert_eq!(
            link_row(&link),
            "edit  expires 1970-01-01  password  2/5 downloads  revoked"
        );
        let request = FileRequestRow {
            id: Uuid::nil(),
            title: "Receipts".into(),
            expires_at: None,
            closed: false,
            uploads: 3,
        };
        assert_eq!(request_row(&request), "Receipts  open  3 uploads");
    }
}
