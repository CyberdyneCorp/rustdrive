//! The `rustdrive` command-line client (phase 4b, decisions D-4b.4 and C11). It talks to the
//! server only through `rustdrive-client` (C15), and styles its human output on a terminal with
//! Termite ([`pretty`]; decision D10, reversed in visual-refresh).
//!
//! The binary flattens [`ClientCommand`] into its commands and calls [`run`]; tests call
//! [`execute_in`] in process with captured streams and a temporary [`Environment`] (C14).
//! Every outcome maps through the exit-code table in [`exit`].

pub mod args;
mod commands;
pub mod exit;
pub mod output;
pub mod paths;
pub mod pretty;
mod remote;
pub mod session;

use std::process::ExitCode;

pub use args::{ClientCommand, ClientGlobals};
pub use exit::{Exit, Failure};
pub use output::{Io, Output, with_std_io};
pub use session::Environment;

/// Runs `command` on a current-thread runtime and returns the process exit code.
pub fn run(command: ClientCommand, globals: &ClientGlobals, io: &mut Io<'_>) -> ExitCode {
    let output = Output::new(globals, &pretty::Terminal::detect());
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            let failure = Failure::new(Exit::Failure, format!("cannot start the runtime: {err}"));
            return output.fail(io, &failure).into();
        }
    };
    runtime.block_on(execute(command, globals, io)).into()
}

/// Runs `command` with the user's own token store, settings and caches, reporting a failure
/// on stderr; returns how it ended.
pub async fn execute(command: ClientCommand, globals: &ClientGlobals, io: &mut Io<'_>) -> Exit {
    execute_in(command, globals, &Environment::from_os(), io).await
}

/// Like [`execute`], with the local state in `env`.
pub async fn execute_in(
    command: ClientCommand,
    globals: &ClientGlobals,
    env: &Environment,
    io: &mut Io<'_>,
) -> Exit {
    let output = Output::new(globals, &env.terminal);
    let ctx = session::Context {
        globals,
        env,
        output,
    };
    match dispatch(command, ctx, io).await {
        Ok(()) => Exit::Success,
        Err(failure) => output.fail(io, &failure),
    }
}

/// Every command, by name, to its handler in `commands/*.rs`.
#[expect(
    clippy::cognitive_complexity,
    reason = "clippy counts each arm's expanded `.await`; a flat table of 16 arms, SonarSource \
              cognitive complexity 1"
)]
async fn dispatch(
    command: ClientCommand,
    ctx: session::Context<'_>,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    match command {
        ClientCommand::Login(args) => commands::auth::login(args, ctx, io).await,
        ClientCommand::Logout => commands::auth::logout(ctx, io).await,
        ClientCommand::Whoami => commands::auth::whoami(ctx, io).await,
        ClientCommand::Ls(args) => commands::ls::run(args, ctx, io).await,
        ClientCommand::Cp(args) => commands::cp::run(args, ctx, io).await,
        ClientCommand::Mv(args) => commands::mv::run(args, ctx, io).await,
        ClientCommand::Rm(args) => commands::rm::run(args, ctx, io).await,
        ClientCommand::Meta(command) => commands::meta::run(command, ctx, io).await,
        ClientCommand::Insights(args) => commands::insights::run(args, ctx, io).await,
        ClientCommand::Sync(args) => commands::sync::run(args, ctx, io).await,
        ClientCommand::Share(command) => commands::share::run(command, ctx, io).await,
        ClientCommand::Link(command) => commands::link::run(command, ctx, io).await,
        ClientCommand::Request(command) => commands::request::run(command, ctx, io).await,
        ClientCommand::Changes(args) => commands::changes::run(args, ctx, io).await,
        ClientCommand::Audit(command) => commands::audit::run(command, ctx, io).await,
        ClientCommand::Usage => commands::usage::run(ctx, io).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{AuditCommand, AuditVerifyArgs, PathArg, ShareCommand};
    use crate::paths::RemotePath;

    fn run_captured(command: ClientCommand, globals: &ClientGlobals) -> (ExitCode, String) {
        let (mut out, mut err, mut input) = (Vec::new(), Vec::new(), std::io::empty());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive: false,
        };
        let code = run(command, globals, &mut io);
        assert_eq!(String::from_utf8_lossy(&out), "");
        (code, String::from_utf8_lossy(&err).into_owned())
    }

    #[test]
    fn run_maps_a_failure_to_its_exit_code_and_reports_it() {
        // Refused before any connection, so the user's own session plays no part.
        let verify = ClientCommand::Audit(AuditCommand::Verify(AuditVerifyArgs {
            from: Some(u64::MAX),
        }));
        let (code, err) = run_captured(verify, &ClientGlobals::default());
        assert_eq!(code, ExitCode::from(2));
        assert_eq!(err, "rustdrive: --from is too large\n");
    }

    #[tokio::test]
    async fn execute_reports_json_errors_with_json() {
        let dir = tempfile::tempdir().unwrap();
        let list = ClientCommand::Share(ShareCommand::List(PathArg {
            path: RemotePath::personal_root(),
        }));
        let globals = ClientGlobals {
            json: true,
            ..ClientGlobals::default()
        };
        let (mut out, mut err, mut input) = (Vec::new(), Vec::new(), std::io::empty());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive: false,
        };
        let env = Environment::in_dir(dir.path());
        assert_eq!(
            execute_in(list, &globals, &env, &mut io).await,
            Exit::Unauthenticated
        );
        let printed: serde_json::Value = serde_json::from_slice(&err).unwrap_or_default();
        assert_eq!(printed["exitCode"], 3);
        assert!(
            printed["detail"]
                .as_str()
                .is_some_and(|m| m.contains("--server"))
        );
    }
}
