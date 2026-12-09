//! `rustdrive admin credits grant --tenant <org> --winston <n>` (phase 6, decision C12, task
//! 3.8): operators add Arweave credits to a tenant, audited as `credits.granted`. There is no
//! REST route that adds credits.
//!
//! Skeleton (W1-CORE): the command line is final; W2-ARCHIVE writes the body.

use anyhow::bail;
use clap::{Args, Subcommand};

use crate::config::Config;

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

#[allow(
    clippy::unused_async,
    reason = "the wave-1 skeleton; W2-ARCHIVE's grant awaits the database"
)]
async fn grant(_config: &Config, args: &GrantArgs) -> anyhow::Result<()> {
    bail!(
        "granting credits to {} is not implemented in this build",
        args.tenant
    )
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
}
