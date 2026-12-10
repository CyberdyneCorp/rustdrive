//! The `rustdrive` server binary.

mod admin;
mod config;
mod health;
mod hooks;
mod logging;
mod mcp;
mod protocols;
mod roles;
mod runtime;
mod sites;
mod telemetry;
mod wiring;
mod worker;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::admin::AdminCommand;
use crate::config::Config;
use crate::roles::RoleSet;

#[derive(Debug, Parser)]
#[command(name = "rustdrive", version, about = "Self-hosted file backend")]
struct Cli {
    /// TOML config file of the server commands (client commands ignore it). Secrets are not
    /// accepted here; see docs/operations.md.
    #[arg(long, global = true, env = "RUSTDRIVE_CONFIG")]
    config: Option<PathBuf>,

    /// `--server`, `--org` and `--json` of the client commands (phase 4b C11).
    #[command(flatten)]
    client: rustdrive_cli::ClientGlobals,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run one or more roles in this process.
    Serve {
        /// Comma-separated roles: api, s3, dav, mcp, sites, worker, hooks.
        #[arg(long = "role", value_name = "ROLES")]
        roles: String,
        /// Apply pending migrations before starting instead of refusing to start.
        #[arg(long)]
        migrate_on_start: bool,
    },
    /// Apply pending database migrations. A shard taking part in an online tenant move is
    /// refused, naming the moves (phase 9, L9).
    Migrate {
        /// Abort the online moves the shards record first (each is torn down and its
        /// destination emptied; a move past cut-over cannot abort), then migrate.
        #[arg(long)]
        abort_online_moves: bool,
    },
    /// Operator commands: key rotation and shredding, audit verification.
    #[command(subcommand)]
    Admin(AdminCommand),
    /// Print the OpenAPI document of the REST API.
    Openapi,
    /// Print the version.
    Version,
    /// Interactive terminal UI.
    #[cfg(feature = "tui")]
    Tui(rustdrive_tui::TuiArgs),
    /// The client commands: `login`, `ls`, `cp`, `share` and the rest (phase 4b C11).
    #[command(flatten)]
    Client(rustdrive_cli::ClientCommand),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Version => {
            print_stdout(&format!("rustdrive {}\n", env!("CARGO_PKG_VERSION")));
            return ExitCode::SUCCESS;
        }
        Command::Openapi => {
            print_stdout(&rustdrive_http::openapi_json());
            return ExitCode::SUCCESS;
        }
        // A client: it reads no server config.
        #[cfg(feature = "tui")]
        Command::Tui(args) => {
            let (server, org) = (cli.client.server.as_deref(), cli.client.org.as_deref());
            return match rustdrive_tui::launch(&args, server, org) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => fail(&format!("{err:#}")),
            };
        }
        // A client of the REST API: it reads no server config.
        Command::Client(command) => {
            return rustdrive_cli::with_std_io(|io| rustdrive_cli::run(command, &cli.client, io));
        }
        _ => {}
    }
    let config = match Config::load(cli.config.as_deref()) {
        Ok(c) => c,
        Err(err) => return fail(&err),
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(r) => r,
        Err(err) => return fail(&err),
    };
    // The span exporter runs on the runtime, so telemetry starts inside it.
    let telemetry = {
        let _entered = runtime.enter();
        telemetry::init(&config, &service_name(&cli.command))
    };
    let telemetry = match telemetry {
        Ok(t) => t,
        Err(err) => return fail(&format!("{err:#}")),
    };
    let status = match runtime.block_on(run(config, cli.command)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %format!("{err:#}"), "exiting");
            let status = fail(&format!("{err:#}"));
            admin::audit::exit_status(&err).unwrap_or(status)
        }
    };
    telemetry.shutdown();
    status
}

/// The `service.name` of traces and the `role` of log lines: the roles a `serve` runs, else the
/// command.
fn service_name(command: &Command) -> String {
    match command {
        Command::Serve { roles, .. } => roles.replace(' ', ""),
        Command::Migrate { .. } => "migrate".into(),
        _ => "admin".into(),
    }
}

async fn run(config: Config, command: Command) -> anyhow::Result<()> {
    match command {
        Command::Serve {
            roles,
            migrate_on_start,
        } => {
            let roles: RoleSet = roles.parse()?;
            runtime::serve(config, roles, migrate_on_start).await
        }
        Command::Migrate { abort_online_moves } => {
            if abort_online_moves {
                abort_online_moves_first(&config).await?;
            }
            migrate(&config).await
        }
        Command::Admin(command) => admin::run(&config, command).await,
        Command::Openapi | Command::Version | Command::Client(_) => Ok(()),
        #[cfg(feature = "tui")]
        Command::Tui(_) => Ok(()),
    }
}

/// Migrates the catalog and every shard, printing one line per database (phase 8, T14), and
/// fails naming those that failed.
async fn migrate(config: &Config) -> anyhow::Result<()> {
    let outcomes = wiring::postgres::migrate_all(config).await;
    wiring::postgres::log_outcomes(&outcomes);
    for outcome in &outcomes {
        print_stdout(&format!("{}\n", outcome.line()));
    }
    wiring::postgres::ensure_migrated(&outcomes)
}

/// `rustdrive migrate --abort-online-moves`: aborts the online moves every configured shard
/// records, printing each, and fails naming a shard where one is left (a move past cut-over,
/// an abort that did not finish in time, a shard that cannot be reached).
async fn abort_online_moves_first(config: &Config) -> anyhow::Result<()> {
    let abort = wiring::moves::online_move_abort(config)?;
    let mut failed = Vec::new();
    for shard in config.database.shard_connections()?.into_keys() {
        match abort.abort_on(&shard, "rustdrive migrate").await {
            Ok(moves) => {
                for id in moves {
                    print_stdout(&format!("shard {shard}: aborted online move {id}\n"));
                }
            }
            Err(err) => {
                print_stdout(&format!("shard {shard}: failed: {err}\n"));
                failed.push(shard.to_string());
            }
        }
    }
    anyhow::ensure!(
        failed.is_empty(),
        "online moves are left on {}; nothing was migrated",
        failed.join(", ")
    );
    Ok(())
}

#[allow(
    clippy::print_stdout,
    reason = "these commands print their output to stdout"
)]
fn print_stdout(text: &str) {
    print!("{text}");
}

fn fail(err: &dyn std::fmt::Display) -> ExitCode {
    eprintln!("rustdrive: {err}");
    ExitCode::FAILURE
}
