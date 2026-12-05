//! Starting the TUI: the tokio runtime for remote calls, a live Termite session, the first
//! messages, and the input loop.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use clap::Args;
use termite::{Session, Theme};

use crate::msg::Msg;
use crate::remote::Remote;
use crate::remote::fake::FakeRemote;
use crate::remote::http::{HttpConfig, HttpRemote};
use crate::runtime::Runtime;
use crate::screens::{ScreenId, browser, login, queue};
use crate::state::State;

/// How long the loop waits for input before it applies finished commands anyway.
const POLL: Duration = Duration::from_millis(50);

/// Threads that drive remote calls; the UI itself runs on the caller's thread.
const IO_THREADS: usize = 2;

/// The arguments of `rustdrive tui`. They live here, not in the binary, so the TUI can grow
/// options without touching the shared `main.rs`. The server and organization come from the
/// client options every client command shares (`--server`, `--org`).
#[derive(Debug, Clone, Default, Args)]
pub struct TuiArgs {
    /// Browse a built-in sample drive instead of a server.
    #[arg(long)]
    pub demo: bool,
}

/// The state a run starts in and the messages that get it going.
pub type Start = (State, Vec<Msg>);

/// `rustdrive tui`: on `server` with the session `rustdrive login` stored, else on the login
/// page with an in-UI device flow. Fails before touching the terminal when there is no server
/// to talk to.
pub fn launch(args: &TuiArgs, server: Option<&str>, org: Option<&str>) -> Result<()> {
    if args.demo {
        return run(Arc::new(FakeRemote::demo()), signed_in());
    }
    let server = server.ok_or_else(|| {
        anyhow!(
            "no server: pass --server URL or set RUSTDRIVE_SERVER (or try `rustdrive tui --demo`)"
        )
    })?;
    let config = HttpConfig::standard(server, org.map(str::to_owned))?;
    let remote = HttpRemote::new(config).with_context(|| format!("cannot use {server}"))?;
    let start = if remote.signed_in() {
        signed_in()
    } else {
        signed_out()
    };
    run(Arc::new(remote), start)
}

/// A start with a stored session: the browser on the personal drive, the caller's permissions
/// (`GET /v1/me`) and the transfers a previous run left unfinished.
pub fn signed_in() -> Start {
    (
        State::new(ScreenId::Browser),
        vec![
            Msg::Browser(browser::Msg::Start),
            Msg::Login(login::Msg::Identify),
            Msg::Queue(queue::Msg::Start),
        ],
    )
}

/// A start without a session: the login page, already asking for a device code.
pub fn signed_out() -> Start {
    (
        State::new(ScreenId::Login),
        vec![Msg::Login(login::Msg::Start)],
    )
}

/// Runs the TUI in the terminal against `remote` until the user quits.
pub fn run(remote: Arc<dyn Remote>, (state, start): Start) -> Result<()> {
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(IO_THREADS)
        .enable_all()
        .build()?;
    let session = Session::live(Theme::default())?;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone())?;
    for msg in start {
        runtime.dispatch(msg)?;
    }
    runtime.run(POLL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_server_it_explains_instead_of_opening_the_terminal() {
        let err = launch(&TuiArgs::default(), None, None).expect_err("no server");
        let text = err.to_string();
        assert!(
            text.contains("--server") && text.contains("RUSTDRIVE_SERVER"),
            "{text}"
        );
        assert!(text.contains("rustdrive tui --demo"), "{text}");
    }

    #[test]
    fn a_signed_in_start_loads_the_drive_the_caller_and_the_saved_queue() {
        let (state, start) = signed_in();
        assert_eq!(state.page, ScreenId::Browser);
        assert_eq!(
            start,
            [
                Msg::Browser(browser::Msg::Start),
                Msg::Login(login::Msg::Identify),
                Msg::Queue(queue::Msg::Start),
            ]
        );
    }

    #[test]
    fn a_signed_out_start_asks_for_a_device_code() {
        let (state, start) = signed_out();
        assert_eq!(state.page, ScreenId::Login);
        assert_eq!(start, [Msg::Login(login::Msg::Start)]);
    }
}
