//! The `rustdrive` server binary.

mod config;
mod logging;
mod roles;
mod runtime;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::config::Config;
use crate::roles::RoleSet;

#[derive(Debug, Parser)]
#[command(name = "rustdrive", version, about = "Self-hosted file backend")]
struct Cli {
    /// TOML config file. Secrets are not accepted here; see docs/operations.md.
    #[arg(long, global = true, env = "RUSTDRIVE_CONFIG")]
    config: Option<PathBuf>,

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
    /// Apply pending database migrations.
    Migrate,
    /// Print the version.
    Version,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if matches!(cli.command, Command::Version) {
        println_version();
        return ExitCode::SUCCESS;
    }
    let config = match Config::load(cli.config.as_deref()) {
        Ok(c) => c,
        Err(err) => return fail(&err),
    };
    logging::init(&config.log);
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(r) => r,
        Err(err) => return fail(&err),
    };
    let result = runtime.block_on(async {
        match cli.command {
            Command::Serve {
                roles,
                migrate_on_start,
            } => {
                let roles: RoleSet = roles.parse()?;
                runtime::serve(config, roles, migrate_on_start).await
            }
            Command::Migrate => migrate(&config).await,
            Command::Version => Ok(()),
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %format!("{err:#}"), "exiting");
            fail(&format!("{err:#}"))
        }
    }
}

async fn migrate(config: &Config) -> anyhow::Result<()> {
    let db = runtime::database(config)?;
    let applied = db.migrate().await?;
    let outcome = if applied.is_empty() {
        "schema is current; nothing applied"
    } else {
        "migrations applied"
    };
    tracing::info!(?applied, "{outcome}");
    Ok(())
}

#[allow(clippy::print_stdout, reason = "the version command prints to stdout")]
fn println_version() {
    println!("rustdrive {}", env!("CARGO_PKG_VERSION"));
}

fn fail(err: &dyn std::fmt::Display) -> ExitCode {
    eprintln!("rustdrive: {err}");
    ExitCode::FAILURE
}
