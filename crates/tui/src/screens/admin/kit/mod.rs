//! What the admin screens share: the table ([`list`]), loading ([`load`]) and polling
//! ([`poll`]) state, the modal dialog ([`dialog`]), colors ([`style`]) and formats ([`fmt`]),
//! and [`Shared`], the part of the section's state every screen may touch: the open dialog and
//! the last outcome shown on a screen's status line.

pub mod dialog;
pub mod fmt;
pub mod list;
pub mod load;
pub mod paged;
pub mod poll;
pub mod style;

use self::dialog::{Dialog, Intent};
use self::load::Load;
use self::style::{Lines, Tone};
use super::Screen;
use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::remote::RemoteError;
use crate::screens::{ScreenId, login};

/// Rows of a full-height table.
pub const ROWS: usize = 14;

/// An outcome shown on one screen's status line until the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flash {
    pub screen: Screen,
    pub tone: Tone,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shared {
    /// The dialog open over a screen. It is open exactly while the root's modal is its screen:
    /// the root tells the section when it closes the modal itself ([`super::closed`]).
    pub dialog: Option<Dialog>,
    pub flash: Option<Flash>,
    /// The last typed confirmation's timer chain.
    pub timers: u64,
    /// A manual refresh ran less than [`super::COOLDOWN`] ago: `r` waits (K7).
    pub cooling: bool,
}

impl Shared {
    /// Opens `dialog` as the root's modal; one of the same kind is replaced in place.
    pub fn open(&mut self, dialog: Dialog) -> Vec<RootCmd> {
        let screen = dialog.screen();
        let shown = self.dialog.as_ref().is_some_and(|d| d.screen() == screen);
        self.dialog = Some(dialog);
        if shown {
            return Vec::new();
        }
        vec![RootCmd::Action(Action::Show(ScreenId::Admin(screen)))]
    }

    /// Opens a typed confirmation with a new timer chain: it closes after 60 s without input.
    pub fn open_typed(&mut self, mut dialog: Dialog) -> Vec<RootCmd> {
        self.timers += 1;
        let generation = self.timers;
        if let Some(form) = dialog.form_mut() {
            form.generation = generation;
        }
        let mut cmds = self.open(dialog);
        cmds.push(RootCmd::Admin(super::Cmd::Expire { generation }));
        cmds
    }

    /// Closes the dialog and the root's modal, if one is open.
    pub fn close(&mut self) -> Vec<RootCmd> {
        match self.dialog.take() {
            Some(_) => vec![RootCmd::Action(Action::Back)],
            None => Vec::new(),
        }
    }

    /// The open dialog, if it does `intent`.
    pub fn dialog_for(&mut self, intent: &Intent) -> Option<&mut Dialog> {
        self.dialog.as_mut().filter(|d| d.intent == *intent)
    }

    /// The answer to the request of `intent`'s dialog: on success the dialog closes and the
    /// outcome shows on `screen`'s status line; on failure the dialog stays open with the
    /// server's message (no retry), and the root shows the error.
    pub fn settle<T>(
        &mut self,
        screen: Screen,
        intent: &Intent,
        result: &Result<T, RemoteError>,
        success: impl FnOnce() -> String,
    ) -> Vec<RootCmd> {
        match result {
            Ok(_) => {
                let cmds = match self.dialog_for(intent) {
                    Some(_) => self.close(),
                    None => Vec::new(),
                };
                self.flash(screen, Tone::Ok, success());
                cmds
            }
            Err(error) => {
                if let Some(dialog) = self.dialog_for(intent) {
                    dialog.refused(error.to_string());
                }
                // Still shown once the dialog is closed.
                self.flash(screen, Tone::Bad, error.to_string());
                failure(screen, error.clone())
            }
        }
    }

    pub fn flash(&mut self, screen: Screen, tone: Tone, text: impl Into<String>) {
        self.flash = Some(Flash {
            screen,
            tone,
            text: text.into(),
        });
    }

    /// The status line of `screen`, if the last outcome was its.
    pub fn flash_of(&self, screen: Screen) -> Option<&Flash> {
        self.flash.as_ref().filter(|f| f.screen == screen)
    }
}

/// A failed request of `screen`: the root shows it (and signs out on a 401). A refusal (403)
/// also re-reads the caller's permissions (K8), so a withdrawn permission hides what it gated.
pub fn failure(screen: Screen, error: RemoteError) -> Vec<RootCmd> {
    let forbidden = matches!(error, RemoteError::Forbidden { .. });
    let mut cmds = vec![RootCmd::Fail {
        screen: ScreenId::Admin(screen),
        error,
    }];
    if forbidden {
        cmds.push(RootCmd::Login(login::Cmd::Identify));
    }
    cmds
}

/// The top of a screen: its title and summary, then the status line (the last outcome, a load
/// failure over the data it leaves in place, or that a load is running).
pub fn top(out: &mut Lines, shared: &Shared, screen: Screen, detail: &str, load: &Load) {
    out.spans(vec![
        style::span(screen.title(), Tone::Accent),
        style::span(format!("  {detail}"), Tone::Muted),
    ]);
    match (&load.error, shared.flash_of(screen), load.loading) {
        (Some(error), _, _) => {
            let stale = if load.loaded {
                " · showing the last answer"
            } else {
                ""
            };
            out.text(
                style::badge(&format!("{error}{stale}"), Tone::Bad),
                Tone::Bad,
            );
        }
        (None, Some(flash), _) => out.text(style::badge(&flash.text, flash.tone), flash.tone),
        (None, None, true) => out.text("◌ loading…", Tone::Muted),
        (None, None, false) => out.blank(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::admin::kit::dialog::Field;

    #[test]
    fn a_refused_request_keeps_the_dialog_and_rechecks_permissions() {
        let mut shared = Shared::default();
        let intent = Intent::CreateGroup;
        let dialog = Dialog::form(
            Screen::Groups,
            "New",
            intent.clone(),
            vec![Field::text("Name", "x")],
        );
        let opened = shared.open(dialog);
        assert_eq!(
            opened,
            [RootCmd::Action(Action::Show(ScreenId::Admin(Screen::Form)))]
        );
        let refused: Result<(), _> = Err(RemoteError::Forbidden {
            message: "no".into(),
        });
        let cmds = shared.settle(Screen::Groups, &intent, &refused, String::new);
        assert!(cmds.contains(&RootCmd::Login(login::Cmd::Identify)));
        assert_eq!(
            shared.dialog.as_ref().and_then(|d| d.error.as_deref()),
            Some("permission denied: no")
        );
        let done: Result<(), RemoteError> = Ok(());
        let cmds = shared.settle(Screen::Groups, &intent, &done, || "Created x.".into());
        assert_eq!(cmds, [RootCmd::Action(Action::Back)]);
        assert_eq!(shared.dialog, None);
        assert_eq!(shared.flash_of(Screen::Groups).unwrap().text, "Created x.");
        assert_eq!(shared.flash_of(Screen::Jobs), None);
    }

    #[test]
    fn an_answer_after_the_dialog_closed_closes_nothing() {
        let mut shared = Shared::default();
        let done: Result<(), RemoteError> = Ok(());
        let cmds = shared.settle(Screen::Groups, &Intent::CreateGroup, &done, || "ok".into());
        assert!(cmds.is_empty(), "never Back: that would leave the screen");
    }
}
