//! Commands: the remote work `update` asks for. The runtime runs each one on a Termite worker
//! and feeds the message it produces back into `update` (decision D-4c.1).

use crate::keys::Action;
use crate::msg::Msg;
use crate::remote::{Remote, RemoteError};
use crate::screens::{
    ScreenId, activity, admin, audit, browser, home, login, operator, palette, preview, queue,
    search, share,
};
use crate::theme::Theme;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// A root action a screen asks for (open a modal, show a page). `update` applies it at
    /// once; it never reaches the runner.
    Action(Action),
    /// A failure a screen accepted as current (not a stale reply). `update` shows it at once,
    /// as if [`Msg::Failed`] had arrived; it never reaches the runner.
    Fail {
        screen: ScreenId,
        error: RemoteError,
    },
    /// Put this text on the clipboard (a created share link's URL). The runtime does it on
    /// the UI thread; it never reaches the runner.
    Copy(String),
    /// Save the theme to `tui.toml` (`Ctrl+t`). The runtime does it on the UI thread; it never
    /// reaches the runner.
    SaveTheme(Theme),
    Login(login::Cmd),
    Home(home::Cmd),
    Browser(browser::Cmd),
    Queue(queue::Cmd),
    Activity(activity::Cmd),
    Preview(preview::Cmd),
    Share(share::Cmd),
    Search(search::Cmd),
    Palette(palette::Cmd),
    Audit(audit::Cmd),
    Admin(admin::Cmd),
    Operator(operator::Cmd),
}

impl Cmd {
    /// The screen whose remote work this is, which receives its failure; `None` for a root
    /// action.
    pub fn screen(&self) -> Option<ScreenId> {
        Some(match self {
            Self::Action(_) | Self::Copy(_) | Self::SaveTheme(_) => return None,
            Self::Fail { screen, .. } => *screen,
            Self::Login(_) => ScreenId::Login,
            Self::Home(_) => ScreenId::Home,
            Self::Browser(_) => ScreenId::Browser,
            Self::Queue(_) => ScreenId::Queue,
            Self::Activity(_) => ScreenId::Activity,
            Self::Preview(_) => ScreenId::Preview,
            Self::Share(_) => ScreenId::Share,
            Self::Search(_) => ScreenId::Search,
            Self::Palette(_) => ScreenId::Palette,
            Self::Audit(_) => ScreenId::Audit,
            Self::Admin(cmd) => cmd.screen(),
            Self::Operator(cmd) => cmd.screen(),
        })
    }
}

/// Runs one command against the server. Called off the UI thread.
pub async fn run(cmd: Cmd, remote: &dyn Remote) -> Option<Msg> {
    let msg = match cmd {
        Cmd::Action(_) | Cmd::Fail { .. } | Cmd::Copy(_) | Cmd::SaveTheme(_) => return None,
        Cmd::Login(cmd) => login::run(cmd, remote).await,
        Cmd::Home(cmd) => home::run(cmd, remote).await,
        Cmd::Browser(cmd) => browser::run(cmd, remote).await,
        Cmd::Queue(cmd) => queue::run(cmd, remote).await,
        Cmd::Activity(cmd) => activity::run(cmd, remote).await,
        Cmd::Preview(cmd) => preview::run(cmd, remote).await,
        Cmd::Share(cmd) => share::run(cmd, remote).await,
        Cmd::Search(cmd) => search::run(cmd, remote).await,
        Cmd::Palette(cmd) => palette::run(cmd, remote).await,
        Cmd::Audit(cmd) => audit::run(cmd, remote).await,
        Cmd::Admin(cmd) => admin::run(cmd, remote).await,
        Cmd::Operator(cmd) => operator::run(cmd, remote).await,
    };
    Some(msg)
}
