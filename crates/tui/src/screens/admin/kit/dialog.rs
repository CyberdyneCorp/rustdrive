//! The one modal of the Admin section, in three kinds (K10):
//!
//! - **confirm**: names the target; `y` confirms, `n` or `Esc` cancels;
//! - **form**: fields with inline errors that keep the input; a typed confirmation (a shred) is
//!   a form whose first field must equal what is shown, that pasting cannot fill (the runtime
//!   drops pastes) and that closes after 60 s without input;
//! - **detail**: read-only text, and a secret the server shows once, with a copy key. Closing
//!   it drops the secret from the state.
//!
//! A dialog never sends anything itself: on submit it hands its [`Intent`] and values to the
//! owning screen, which validates them and sends the request. A failure keeps the dialog open
//! with the server's message; nothing is retried automatically.

use termite::Node;
use uuid::Uuid;

use super::style::{self, Lines, Tone, span};
use crate::keys::Action;
use crate::remote::Secret;
use crate::remote::admin::types::{Policy, PolicyChange, PolicyScope};
use crate::screens::admin::Screen;

/// A typed confirmation's timer ticks this often; one sleeping command at a time, however
/// fast the user types.
pub const TICK: std::time::Duration = std::time::Duration::from_secs(5);

/// After this many ticks without input (60 s) a typed confirmation closes and sends nothing.
pub const IDLE_TICKS: u32 = 12;

/// What a dialog does when confirmed or submitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// Only shows something.
    Show,
    /// A list's text filter.
    Filter(Screen),
    JobKind,
    Requeue(Uuid),
    Rotate,
    ShredTenant(Uuid),
    ShredBlob,
    /// The typed confirmation of a blob shred.
    ShredVersion(Uuid),
    CreateGroup,
    DeleteGroup(Uuid),
    AddMember(Uuid),
    RemoveMember(Uuid, String),
    AuditJump,
    AuditExport,
    Anchoring,
    AddHost,
    SaveEgress,
    CreateWebhook,
    EditWebhook(Uuid),
    DeleteWebhook(Uuid),
    Replay(Uuid, String),
    TestHook(Uuid),
    UploadHook,
    DeleteBinding(Uuid),
    /// Turning a binding's fail-open on.
    FailOpen(Uuid),
    Pinning,
    CreateAlias,
    DeleteAlias(String),
    CreateKey,
    RevokeKey(String),
    /// Set or clear a user's storage cap.
    SetCap(String),
    ClearCap(String),
    /// The folder whose policy to change.
    FindPolicy,
    /// The form with this policy's rules.
    EditPolicy(Box<Policy>),
    /// The confirmation of a previewed change: exactly what is sent.
    SetPolicy(Box<PolicyChange>),
    CancelPolicyChange(PolicyScope),
    PlaceHold,
    AddHoldTargets(Uuid),
    LiftHold(Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    /// Shown as dots; never filled from the server.
    Secret,
    /// `on` or `off`; Space flips it.
    Toggle,
    /// One of the options; Space takes the next.
    Choice(&'static [&'static str]),
}

/// `Debug` leaves a [`FieldKind::Secret`] value out.
#[derive(Clone, PartialEq, Eq)]
pub struct Field {
    pub label: &'static str,
    pub value: String,
    pub kind: FieldKind,
    pub hint: Option<&'static str>,
    pub error: Option<String>,
}

impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value: &dyn std::fmt::Debug = match self.kind {
            FieldKind::Secret => &"***",
            _ => &self.value,
        };
        f.debug_struct("Field")
            .field("label", &self.label)
            .field("value", value)
            .field("kind", &self.kind)
            .field("hint", &self.hint)
            .field("error", &self.error)
            .finish()
    }
}

impl Field {
    pub fn text(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            kind: FieldKind::Text,
            hint: None,
            error: None,
        }
    }

    pub fn secret(label: &'static str) -> Self {
        Self {
            kind: FieldKind::Secret,
            ..Self::text(label, "")
        }
    }

    pub fn toggle(label: &'static str, on: bool) -> Self {
        Self {
            kind: FieldKind::Toggle,
            ..Self::text(label, if on { "on" } else { "off" })
        }
    }

    pub fn choice(label: &'static str, options: &'static [&'static str]) -> Self {
        Self {
            kind: FieldKind::Choice(options),
            ..Self::text(label, options.first().copied().unwrap_or_default())
        }
    }

    #[must_use]
    pub fn hint(mut self, hint: &'static str) -> Self {
        self.hint = Some(hint);
        self
    }

    fn type_char(&mut self, c: char) {
        match self.kind {
            FieldKind::Text | FieldKind::Secret => self.value.push(c),
            FieldKind::Toggle if c == ' ' => {
                let on = self.value == "on";
                if on { "off" } else { "on" }.clone_into(&mut self.value);
            }
            FieldKind::Choice(options) if c == ' ' => {
                let at = options.iter().position(|o| *o == self.value).unwrap_or(0);
                self.value = options[(at + 1) % options.len()].to_owned();
            }
            FieldKind::Toggle | FieldKind::Choice(_) => {}
        }
    }

    fn shown(&self) -> String {
        match self.kind {
            FieldKind::Secret => "•".repeat(self.value.chars().count()),
            FieldKind::Toggle if self.value == "on" => "[x] on".to_owned(),
            FieldKind::Toggle => "[ ] off".to_owned(),
            FieldKind::Choice(options) => options
                .iter()
                .map(|o| {
                    if *o == self.value {
                        format!("({o})")
                    } else {
                        format!(" {o} ")
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
            FieldKind::Text => self.value.clone(),
        }
    }
}

/// One line of a dialog's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub tone: Tone,
    pub link: Option<String>,
}

impl Line {
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            link: None,
        }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(text, Tone::Plain)
    }

    pub fn link(text: impl Into<String>, url: &str) -> Self {
        Self {
            link: Some(url.to_owned()),
            ..Self::new(text, Tone::Accent)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub fields: Vec<Field>,
    pub focus: usize,
    /// A typed confirmation: the first field must equal this.
    pub expect: Option<String>,
    /// The timer chain of a typed confirmation ([`super::Shared::open_typed`]); ticks of
    /// another chain are ignored.
    pub generation: u64,
    /// Ticks since the last key of a typed confirmation.
    pub idle: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Confirm,
    Form(Form),
    /// Read-only; `secret` is shown once and copied with `c`.
    Detail {
        secret: Option<Secret>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    pub owner: Screen,
    pub title: String,
    pub intent: Intent,
    pub body: Vec<Line>,
    pub kind: Kind,
    /// The request is in flight.
    pub busy: bool,
    /// The server's answer to the last attempt.
    pub error: Option<String>,
}

/// What a key did in a dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    /// Confirmed or submitted with these values; the owner sends the request.
    Submit(Vec<String>),
    Close,
    /// Copy this to the clipboard.
    Copy(Secret),
}

impl Dialog {
    pub fn confirm(owner: Screen, title: &str, intent: Intent, body: Vec<Line>) -> Self {
        Self {
            owner,
            title: title.to_owned(),
            intent,
            body,
            kind: Kind::Confirm,
            busy: false,
            error: None,
        }
    }

    pub fn form(owner: Screen, title: &str, intent: Intent, fields: Vec<Field>) -> Self {
        Self {
            kind: Kind::Form(Form {
                fields,
                focus: 0,
                expect: None,
                generation: 0,
                idle: 0,
            }),
            ..Self::confirm(owner, title, intent, Vec::new())
        }
    }

    /// A form whose single field must be typed to equal `expect`.
    pub fn typed(
        owner: Screen,
        title: &str,
        intent: Intent,
        label: &'static str,
        expect: String,
    ) -> Self {
        let mut dialog = Self::form(owner, title, intent, vec![Field::text(label, "")]);
        if let Kind::Form(form) = &mut dialog.kind {
            form.expect = Some(expect);
        }
        dialog
    }

    pub fn detail(owner: Screen, title: &str, body: Vec<Line>, secret: Option<String>) -> Self {
        Self {
            kind: Kind::Detail {
                secret: secret.map(Secret::new),
            },
            ..Self::confirm(owner, title, Intent::Show, body)
        }
    }

    /// Adds a field to a form, such as the reason beside a typed confirmation.
    #[must_use]
    pub fn with_field(mut self, field: Field) -> Self {
        if let Some(form) = self.form_mut() {
            form.fields.push(field);
        }
        self
    }

    #[must_use]
    pub fn with_body(mut self, body: Vec<Line>) -> Self {
        self.body = body;
        self
    }

    /// The modal screen this dialog shows on.
    pub fn screen(&self) -> Screen {
        match self.kind {
            Kind::Confirm => Screen::Confirm,
            Kind::Form(_) => Screen::Form,
            Kind::Detail { .. } => Screen::Detail,
        }
    }

    pub fn form_mut(&mut self) -> Option<&mut Form> {
        match &mut self.kind {
            Kind::Form(form) => Some(form),
            _ => None,
        }
    }

    /// Marks `field` wrong, keeping every input.
    pub fn field_error(&mut self, field: usize, message: impl Into<String>) {
        let slot = self.form_mut().and_then(|f| f.fields.get_mut(field));
        if let Some(slot) = slot {
            slot.error = Some(message.into());
        }
    }

    /// The server refused: show why and keep the input.
    pub fn refused(&mut self, message: String) {
        self.busy = false;
        self.error = Some(message);
    }

    /// Handles a key or palette action.
    pub fn on_action(&mut self, action: Action) -> Outcome {
        if self.busy && !matches!(action, Action::Admin(crate::screens::admin::Action::Close)) {
            return Outcome::Nothing;
        }
        match (&mut self.kind, action) {
            (_, Action::Admin(crate::screens::admin::Action::Close)) => Outcome::Close,
            (Kind::Confirm, Action::Admin(crate::screens::admin::Action::Confirm)) => {
                self.busy = true;
                Outcome::Submit(Vec::new())
            }
            (
                Kind::Detail {
                    secret: Some(secret),
                },
                Action::Admin(crate::screens::admin::Action::Copy),
            ) => Outcome::Copy(secret.clone()),
            (Kind::Form(form), action) => form_action(form, action, &mut self.busy),
            _ => Outcome::Nothing,
        }
    }

    pub fn view(&self, key: u64) -> Node {
        let mut out = Lines::new(key);
        out.text(self.title.clone(), Tone::Accent);
        out.rule(64);
        for body in &self.body {
            out.spans(vec![match &body.link {
                Some(url) => style::link(body.text.clone(), url),
                None => span(body.text.clone(), body.tone),
            }]);
        }
        out.blank();
        match &self.kind {
            Kind::Form(form) => form_rows(form, &mut out),
            Kind::Detail {
                secret: Some(secret),
            } => {
                out.spans(vec![
                    span("Secret  ", Tone::Muted),
                    span(secret.expose().to_owned(), Tone::Strong),
                ]);
                out.text(
                    "Shown this once: copy it now. It is not kept once this dialog closes.",
                    Tone::Warn,
                );
            }
            _ => {}
        }
        out.blank();
        if let Some(error) = &self.error {
            out.text(style::badge(error, Tone::Bad), Tone::Bad);
        }
        out.text(self.footer(), Tone::Muted);
        out.column()
    }

    fn footer(&self) -> String {
        if self.busy {
            return "Working… (Esc closes; the request still completes)".to_owned();
        }
        match &self.kind {
            Kind::Confirm => "y confirm · n or Esc cancel".to_owned(),
            Kind::Form(form) if form.expect.is_some() && form.fields.len() > 1 => {
                "Type it exactly · Tab next · Enter confirm · Esc cancel · 60 s idle cancels"
                    .to_owned()
            }
            Kind::Form(form) if form.expect.is_some() => {
                "Type it exactly, no pasting · Enter confirm · Esc cancel · 60 s idle cancels"
                    .to_owned()
            }
            Kind::Form(form) if form.fields.len() > 1 => {
                "Enter submit · Tab next field · Space flips a switch · Esc cancel".to_owned()
            }
            Kind::Form(_) => "Enter submit · Esc cancel".to_owned(),
            Kind::Detail { secret: Some(_) } => "c copy the secret · Esc close".to_owned(),
            Kind::Detail { secret: None } => "Esc close".to_owned(),
        }
    }
}

fn form_action(form: &mut Form, action: Action, busy: &mut bool) -> Outcome {
    let count = form.fields.len();
    match action {
        Action::Type(c) => {
            if let Some(field) = form.fields.get_mut(form.focus) {
                field.type_char(c);
                field.error = None;
            }
            arm(form)
        }
        Action::Erase => {
            if let Some(field) = form.fields.get_mut(form.focus)
                && matches!(field.kind, FieldKind::Text | FieldKind::Secret)
            {
                field.value.pop();
                field.error = None;
            }
            arm(form)
        }
        Action::NextField => {
            form.focus = (form.focus + 1) % count.max(1);
            Outcome::Nothing
        }
        Action::PreviousField => {
            form.focus = (form.focus + count.max(1) - 1) % count.max(1);
            Outcome::Nothing
        }
        Action::Submit => submit(form, busy),
        _ => Outcome::Nothing,
    }
}

/// On a typed confirmation each key restarts the 60 s count.
fn arm(form: &mut Form) -> Outcome {
    form.idle = 0;
    Outcome::Nothing
}

fn submit(form: &mut Form, busy: &mut bool) -> Outcome {
    if let Some(expect) = &form.expect {
        let typed = form
            .fields
            .first()
            .map(|f| f.value.trim())
            .unwrap_or_default();
        if typed != expect {
            if let Some(field) = form.fields.first_mut() {
                field.error = Some("This does not match; nothing was sent.".to_owned());
            }
            return Outcome::Nothing;
        }
    }
    for field in &mut form.fields {
        field.error = None;
    }
    *busy = true;
    Outcome::Submit(
        form.fields
            .iter()
            .map(|f| f.value.trim().to_owned())
            .collect(),
    )
}

fn form_rows(form: &Form, out: &mut Lines) {
    let width = form.fields.iter().map(|f| f.label.len()).max().unwrap_or(0) + 2;
    for (index, field) in form.fields.iter().enumerate() {
        let focused = index == form.focus;
        let marker = if focused { "▸ " } else { "  " };
        let typing = focused && matches!(field.kind, FieldKind::Text | FieldKind::Secret);
        let cursor = if typing { "▏" } else { "" };
        let label_tone = if focused { Tone::Accent } else { Tone::Plain };
        out.spans(vec![
            span(format!("{marker}{:<width$}", field.label), label_tone),
            span(format!("{}{cursor}", field.shown()), Tone::Strong),
        ]);
        if let Some(error) = &field.error {
            let text = format!("  {:<width$}{}", "", style::badge(error, Tone::Bad));
            out.text(text, Tone::Bad);
        } else if let Some(hint) = field.hint.filter(|_| focused) {
            out.text(format!("  {:<width$}{hint}", ""), Tone::Muted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::admin::Action as Admin;

    fn typed() -> Dialog {
        Dialog::typed(
            Screen::Keys,
            "Shred",
            Intent::ShredTenant(Uuid::nil()),
            "Tenant ID",
            "abc".into(),
        )
    }

    fn type_text(dialog: &mut Dialog, text: &str) -> Vec<Outcome> {
        text.chars()
            .map(|c| dialog.on_action(Action::Type(c)))
            .collect()
    }

    #[test]
    fn a_mistyped_confirmation_sends_nothing_and_says_so() {
        let mut dialog = typed();
        type_text(&mut dialog, "abd");
        assert_eq!(dialog.on_action(Action::Submit), Outcome::Nothing);
        let Kind::Form(form) = &dialog.kind else {
            panic!()
        };
        assert_eq!(form.fields[0].value, "abd", "the input is kept");
        assert!(
            form.fields[0]
                .error
                .as_deref()
                .unwrap()
                .contains("does not match")
        );
        assert!(!dialog.busy);
    }

    #[test]
    fn the_exact_text_submits_it() {
        let mut dialog = typed();
        type_text(&mut dialog, "abc");
        assert_eq!(
            dialog.on_action(Action::Submit),
            Outcome::Submit(vec!["abc".into()])
        );
        assert!(dialog.busy);
        // Busy: keys do nothing until the answer, but Esc still closes.
        assert_eq!(dialog.on_action(Action::Type('x')), Outcome::Nothing);
        assert_eq!(
            dialog.on_action(Action::Admin(Admin::Close)),
            Outcome::Close
        );
    }

    #[test]
    fn a_typed_confirmation_with_a_second_field_still_needs_the_first_typed() {
        let mut dialog = typed().with_field(Field::text("Reason", ""));
        dialog.on_action(Action::NextField);
        type_text(&mut dialog, "settled");
        assert_eq!(dialog.on_action(Action::Submit), Outcome::Nothing);
        dialog.on_action(Action::NextField);
        type_text(&mut dialog, "abc");
        assert_eq!(
            dialog.on_action(Action::Submit),
            Outcome::Submit(vec!["abc".into(), "settled".into()])
        );
    }

    #[test]
    fn each_key_of_a_typed_confirmation_restarts_its_idle_count() {
        let mut dialog = typed();
        dialog.form_mut().unwrap().idle = 7;
        assert_eq!(
            type_text(&mut dialog, "ab"),
            [Outcome::Nothing, Outcome::Nothing]
        );
        assert_eq!(dialog.form_mut().unwrap().idle, 0);
        dialog.form_mut().unwrap().idle = 3;
        dialog.on_action(Action::Erase);
        assert_eq!(dialog.form_mut().unwrap().idle, 0);
    }

    #[test]
    fn switches_and_choices_flip_with_space() {
        let mut form = Dialog::form(
            Screen::AccessKeys,
            "New key",
            Intent::CreateKey,
            vec![
                Field::choice("Kind", &["s3", "webdav"]),
                Field::toggle("Read only", false),
            ],
        );
        form.on_action(Action::Type(' '));
        form.on_action(Action::Type('x'));
        form.on_action(Action::NextField);
        form.on_action(Action::Type(' '));
        assert_eq!(
            form.on_action(Action::Submit),
            Outcome::Submit(vec!["webdav".into(), "on".into()])
        );
    }

    #[test]
    fn a_secret_is_copied_and_masked_in_forms() {
        let mut detail =
            Dialog::detail(Screen::AccessKeys, "Key", Vec::new(), Some("s3cr3t".into()));
        assert_eq!(
            detail.on_action(Action::Admin(Admin::Copy)),
            Outcome::Copy(Secret::new("s3cr3t"))
        );
        assert!(!format!("{detail:?}").contains("s3cr3t"));
        let mut field = Field::secret("Token");
        field.type_char('x');
        field.type_char('q');
        assert_eq!(field.shown(), "••");
        assert!(!format!("{field:?}").contains("xq"), "{field:?}");
    }

    #[test]
    fn a_refusal_keeps_the_form_open_with_the_message() {
        let mut form = Dialog::form(
            Screen::Groups,
            "New",
            Intent::CreateGroup,
            vec![Field::text("Name", "x")],
        );
        form.on_action(Action::Submit);
        form.refused("a group named `x` exists (HTTP 409)".into());
        assert!(!form.busy);
        assert_eq!(
            form.error.as_deref(),
            Some("a group named `x` exists (HTTP 409)")
        );
    }
}
