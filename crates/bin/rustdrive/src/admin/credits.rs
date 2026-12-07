//! `rustdrive admin credits grant --tenant <org> --winston <n>` (phase 6, decision C12, task
//! 3.8): operators add Arweave credits to a tenant, audited as `credits.granted`. There is no
//! REST route that adds credits.
//!
//! The command acts as the operator (`operator:cli` in the audit log) through the database; it
//! needs no running server.

use anyhow::bail;
use clap::{Args, Subcommand};
use rustdrive_application::ErrorCode;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::usecases::credits;
use rustdrive_application::usecases::keys::operator;
use rustdrive_domain::{OrgId, Winston};

use crate::config::Config;
use crate::wiring;

#[derive(Debug, Subcommand)]
pub enum CreditsCommand {
    /// Add credits to a tenant's balance (audited).
    Grant(GrantArgs),
}

#[derive(Debug, Args)]
pub struct GrantArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
    /// Amount in winston (10^-12 AR), at least 1.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub winston: u64,
}

pub async fn run(config: &Config, command: CreditsCommand) -> anyhow::Result<()> {
    match command {
        CreditsCommand::Grant(args) => grant(config, &args).await,
    }
}

async fn grant(config: &Config, args: &GrantArgs) -> anyhow::Result<()> {
    let uow = wiring::postgres::unit_of_work(&wiring::postgres::database(config)?);
    let org = OrgId::new(&args.tenant);
    let amount = Winston::new(args.winston);
    match credits::grant(&*uow, &SystemClock, &org, amount, &operator()).await {
        Ok(granted) => {
            print_stdout(&render(&args.tenant, amount, granted.balance));
            Ok(())
        }
        Err(err) if err.is(ErrorCode::NotFound) => {
            bail!("no tenant for organization `{}`", args.tenant)
        }
        Err(err) => Err(err.into()),
    }
}

/// The command's output, as documented in `docs/storage/arweave.md`.
fn render(org: &str, amount: Winston, balance: Winston) -> String {
    format!("granted {amount} winston to tenant {org}; balance {balance} winston\n")
}

#[allow(clippy::print_stdout, reason = "the command prints its report")]
fn print_stdout(text: &str) {
    print!("{text}");
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: CreditsCommand,
    }

    #[test]
    fn grant_takes_a_tenant_and_a_positive_amount() {
        let cli = Cli::try_parse_from(["credits", "grant", "--tenant", "org-a", "--winston", "5"]);
        let CreditsCommand::Grant(args) = cli.unwrap().command;
        assert_eq!((args.tenant.as_str(), args.winston), ("org-a", 5));
        let zero = ["credits", "grant", "--tenant", "org-a", "--winston", "0"];
        assert!(Cli::try_parse_from(zero).is_err());
        assert!(Cli::try_parse_from(["credits", "grant", "--winston", "5"]).is_err());
    }

    #[test]
    fn the_output_names_the_amount_and_the_new_balance() {
        let out = render("org-a", Winston::new(5), Winston::new(12));
        assert_eq!(
            out,
            "granted 5 winston to tenant org-a; balance 12 winston\n"
        );
    }
}
