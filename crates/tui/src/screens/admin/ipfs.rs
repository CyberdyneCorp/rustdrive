//! Admin → IPFS (K9): the tenant's remote pinning service. The token is write-only: the server
//! says only whether one is stored, and the form's token field starts empty, shows dots, and
//! keeps the stored token when left empty. `e` edits the settings.

use termite::Node;

use super::kit::dialog::{Dialog, Field, Intent};
use super::kit::load::Load;
use super::kit::style::{Lines, Tone, badge, span};
use super::kit::{Shared, failure, top};
use super::{Action, Cmd as AdminCmd, Panel, Screen, needs, screen_key};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key};
use crate::remote::admin::types::{Pinning, PinningForm};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;

const HERE: &[ScreenId] = &[Screen::Ipfs.id()];

pub const BINDINGS: &[Binding] = &[screen_key(
    Action::Edit,
    "Edit the pinning service",
    &[&[Key::Char('e')]],
    HERE,
    needs::ADMIN_ROLE,
)];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub pinning: Option<Pinning>,
    pub load: Load,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Loaded {
        request: u64,
        result: RemoteResult<Pinning>,
    },
    Saved(RemoteResult<Pinning>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load { request: u64 },
    Save(PinningForm),
}

fn cmd(cmd: Cmd) -> RootCmd {
    RootCmd::Admin(AdminCmd::Ipfs(cmd))
}

/// The form's values as settings, or the field to fix and why.
fn form(values: &[String]) -> Result<PinningForm, (usize, &'static str)> {
    let endpoint = values.first().map_or("", |v| v.trim()).to_owned();
    let rest = endpoint.strip_prefix("https://").unwrap_or_default();
    if rest.is_empty() || rest.contains(char::is_whitespace) {
        return Err((
            0,
            "The service's https URL, such as https://api.pinata.cloud/psa.",
        ));
    }
    let token = values.get(1).filter(|t| !t.is_empty()).cloned();
    let enabled = values.get(2).is_some_and(|v| v == "on");
    Ok(PinningForm {
        endpoint,
        token,
        enabled,
    })
}

impl State {
    fn load(&mut self) -> Vec<RootCmd> {
        self.load
            .begin()
            .map(|request| cmd(Cmd::Load { request }))
            .into_iter()
            .collect()
    }

    fn edit(&self, shared: &mut Shared) -> Vec<RootCmd> {
        let current = self.pinning.clone().unwrap_or_default();
        let token_hint = if current.token_set {
            "a token is stored: leave empty to keep it"
        } else {
            "no token stored yet"
        };
        shared.open(Dialog::form(
            Screen::Ipfs,
            "Remote pinning",
            Intent::Pinning,
            vec![
                Field::text("Endpoint", current.endpoint.unwrap_or_default())
                    .hint("the Pinning Service API URL, https only"),
                Field::secret("Access token").hint(token_hint),
                Field::toggle("Enabled", current.enabled),
            ],
        ))
    }
}

pub fn update(state: &mut State, shared: &mut Shared, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded { request, result } if state.load.accept(request) => match result {
            Ok(pinning) => {
                state.pinning = Some(pinning);
                state.load.succeeded();
                Vec::new()
            }
            Err(error) => {
                state.load.failed(&error);
                failure(Screen::Ipfs, error)
            }
        },
        Msg::Loaded { .. } => Vec::new(),
        Msg::Saved(result) => {
            let cmds = shared.settle(Screen::Ipfs, &Intent::Pinning, &result, || {
                "Pinning settings saved.".to_owned()
            });
            if let Ok(pinning) = result {
                state.pinning = Some(pinning);
            }
            cmds
        }
    }
}

impl Panel for State {
    fn shown(&mut self, _shared: &mut Shared) -> Vec<RootCmd> {
        self.load()
    }

    fn on_action(&mut self, shared: &mut Shared, action: RootAction) -> Vec<RootCmd> {
        match action {
            RootAction::Admin(Action::Reload) => self.load(),
            RootAction::Admin(Action::Edit) => self.edit(shared),
            _ => Vec::new(),
        }
    }

    fn submit(&mut self, shared: &mut Shared, intent: Intent, values: Vec<String>) -> Vec<RootCmd> {
        if intent != Intent::Pinning {
            return Vec::new();
        }
        match form(&values) {
            Ok(form) => vec![cmd(Cmd::Save(form))],
            Err((field, problem)) => {
                if let Some(dialog) = shared.dialog.as_mut() {
                    dialog.busy = false;
                    dialog.field_error(field, problem);
                }
                Vec::new()
            }
        }
    }

    fn interrupted(&mut self) {
        self.load.interrupted();
    }

    fn forget(&mut self) {
        let request = self.load.request;
        *self = Self::default();
        self.load.request = request + 1;
    }

    fn view(&self, shared: &Shared) -> Node {
        let mut out = Lines::new(Screen::Ipfs.key_base());
        top(
            &mut out,
            shared,
            Screen::Ipfs,
            "remote pinning keeps published CIDs online",
            &self.load,
        );
        out.blank();
        if let Some(pinning) = &self.pinning {
            settings(&mut out, pinning);
        }
        out.blank();
        out.spans(vec![
            span("e", Tone::Accent),
            span(" edit   ", Tone::Muted),
            span("r", Tone::Accent),
            span(" reload", Tone::Muted),
        ]);
        out.column()
    }
}

fn settings(out: &mut Lines, pinning: &Pinning) {
    let row = |out: &mut Lines, label: &str, value: String, tone: Tone| {
        out.spans(vec![
            span(format!("  {label:<14}"), Tone::Muted),
            span(value, tone),
        ]);
    };
    let (state, tone) = match (pinning.enabled, &pinning.endpoint) {
        (true, Some(_)) => ("enabled", Tone::Ok),
        (false, Some(_)) => ("disabled", Tone::Warn),
        (_, None) => ("not configured", Tone::Muted),
    };
    row(out, "Status", badge(state, tone), tone);
    let endpoint = pinning.endpoint.clone().unwrap_or_else(|| "—".to_owned());
    row(out, "Endpoint", endpoint, Tone::Plain);
    let (token, tone) = if pinning.token_set {
        ("•••••••• stored (never shown)", Tone::Plain)
    } else {
        ("none", Tone::Warn)
    };
    row(out, "Access token", token.to_owned(), tone);
    let by = pinning.updated_by.clone().unwrap_or_else(|| "—".to_owned());
    row(out, "Updated by", by, Tone::Muted);
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Msg {
    match cmd {
        Cmd::Load { request } => Msg::Loaded {
            request,
            result: remote.pinning().await,
        },
        Cmd::Save(form) => Msg::Saved(remote.set_pinning(form).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_token_keeps_the_stored_one() {
        let values = |token: &str| {
            vec![
                "https://pin.example".to_owned(),
                token.to_owned(),
                "on".to_owned(),
            ]
        };
        assert_eq!(form(&values("")).unwrap().token, None);
        assert_eq!(form(&values("t0k")).unwrap().token.as_deref(), Some("t0k"));
        assert!(form(&["http://pin.example".to_owned()]).is_err());
    }

    #[test]
    fn the_form_never_carries_the_stored_token_back() {
        let state = State {
            pinning: Some(Pinning {
                endpoint: Some("https://pin.example".into()),
                enabled: true,
                token_set: true,
                updated_by: None,
            }),
            ..State::default()
        };
        let mut shared = Shared::default();
        state.edit(&mut shared);
        let dialog = shared.dialog.unwrap();
        let super::super::kit::dialog::Kind::Form(form) = dialog.kind else {
            panic!("a form")
        };
        assert_eq!(form.fields[1].value, "");
    }
}
