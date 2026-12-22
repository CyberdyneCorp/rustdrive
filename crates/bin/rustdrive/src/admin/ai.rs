//! `rustdrive admin ai status|check|purge [--tenant <org>]` (change `ai-metadata-pipeline`,
//! task 4.3): what the operator configured with each tenant's consent and use; a check of the
//! gateway with a built-in sample; and dropping the insights of one tenant, or of every tenant
//! the configured shards hold, in batches, each recorded in the audit log as `ai.purged` by
//! `operator:cli`. An interrupted purge loses nothing; run it again to finish.
//!
//! No output has the gateway's key or address. `status` and `purge` send the gateway nothing,
//! `check` nothing but the sample. They need no running server.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use clap::{Args, Subcommand};
use rustdrive_ai_gateway::HttpModelGateway;
use rustdrive_application::ErrorCode;
use rustdrive_application::ports::model_gateway::{GatewayError, ModelGateway, ModelOperation};
use rustdrive_application::ports::{Clock, clock::SystemClock};
use rustdrive_application::quota::operator as quota;
use rustdrive_application::usecases::ai::{
    AiStatus, PURGE_BATCH, PurgeCause, PurgeReport, USAGE_DAYS, purge_insights, tenant_status,
};
use rustdrive_application::usecases::keys::operator;
use rustdrive_domain::shard::Residency;
use rustdrive_domain::{ConsentState, OrgId, TenantId};
use rustdrive_postgres::Database;
use rustdrive_postgres::shard_admin::TenantHolding;

use super::catalog::{OpenShard, open_shards, tenant_database};
use super::quota::at;
use crate::config::{AiConfig, Config};
use crate::wiring;

#[derive(Debug, Subcommand)]
pub enum AiCommand {
    /// Show whether AI insights are on, for which provider, the files that wait for the
    /// gateway, and each tenant's consent and use. Sends nothing.
    Status,
    /// Ask every configured model about a built-in sample, never a file; exits 1 when one does
    /// not answer.
    Check,
    /// Delete the insights of one tenant, or of every tenant. Audited; the files stay.
    Purge(PurgeArgs),
}

#[derive(Debug, Args)]
pub struct PurgeArgs {
    /// Organization ID of the tenant; every tenant of every configured shard without it.
    #[arg(long)]
    pub tenant: Option<String>,
}

pub async fn run(config: &Config, command: AiCommand) -> anyhow::Result<()> {
    match command {
        AiCommand::Status => status(config).await,
        AiCommand::Check => check(&config.ai).await,
        AiCommand::Purge(PurgeArgs { tenant: Some(org) }) => purge_one(config, &org).await,
        AiCommand::Purge(PurgeArgs { tenant: None }) => purge_all(config).await,
    }
}

async fn status(config: &Config) -> anyhow::Result<()> {
    print_stdout(&render_settings(&config.ai));
    for shard in open_shards(config)? {
        let text = shard_status(&config.ai, &shard).await;
        print_stdout(&text.with_context(|| format!("shard {} did not answer", shard.id))?);
    }
    Ok(())
}

/// The files that wait on the shard, and a line for each of its active tenants.
async fn shard_status(ai: &AiConfig, shard: &OpenShard) -> anyhow::Result<String> {
    let uow = wiring::postgres::unit_of_work(&shard.db);
    let mut tx = uow.begin().await?;
    let waiting = tx.insights().count_waiting().await?;
    tx.rollback().await?;
    let mut text = format!("shard {}: {waiting} files wait for the gateway\n", shard.id);
    let (settings, now) = (ai.settings(), SystemClock.now());
    for holding in active(shard).await? {
        let status = tenant_status(&*uow, &settings, holding.tenant, now).await?;
        text.push_str(&render_tenant(org(&holding), &status));
    }
    Ok(text)
}

/// The tenants the shard serves; a moving or departed one is left to the shard that holds it.
async fn active(shard: &OpenShard) -> anyhow::Result<Vec<TenantHolding>> {
    let mut holdings = shard.admin.holdings().await?;
    holdings.retain(|h| h.residency == Residency::Active);
    Ok(holdings)
}

fn org(holding: &TenantHolding) -> &str {
    holding.org.as_ref().map_or("?", OrgId::as_str)
}

async fn check(ai: &AiConfig) -> anyhow::Result<()> {
    if !ai.enabled {
        bail!("ai.enabled is false: there is no gateway to check");
    }
    let missing = ai.missing(true, true);
    if !missing.is_empty() {
        bail!("missing settings: {}", missing.join(", "));
    }
    let settings = ai.gateway_settings().context("incomplete ai settings")?;
    let gateway = HttpModelGateway::new(&settings).context("ai")?;
    let mut failed = 0;
    for operation in ModelOperation::ALL {
        let started = Instant::now();
        let outcome = gateway.probe(operation).await.map(drop);
        let took = started.elapsed();
        failed += usize::from(is_failure(&outcome));
        print_stdout(&render_check(ai, operation, &outcome, took));
    }
    if failed > 0 {
        bail!("{failed} of the checks failed");
    }
    Ok(())
}

/// An operation without a model is not in use, which is no failure.
fn is_failure(outcome: &Result<(), GatewayError>) -> bool {
    !matches!(outcome, Ok(()) | Err(GatewayError::NotConfigured(_)))
}

async fn purge_one(config: &Config, org: &str) -> anyhow::Result<()> {
    let db = tenant_database(config, org).await?;
    let uow = wiring::postgres::unit_of_work(&db);
    let tenant = match quota::tenant(&*uow, &OrgId::new(org)).await {
        Err(err) if err.is(ErrorCode::NotFound) => bail!("no tenant for organization `{org}`"),
        other => other?,
    };
    let report = purge(&db, tenant).await?;
    print_stdout(&render_purge(org, report));
    Ok(())
}

async fn purge_all(config: &Config) -> anyhow::Result<()> {
    for shard in open_shards(config)? {
        let failed = || format!("shard {} did not answer", shard.id);
        for holding in active(&shard).await.with_context(failed)? {
            let report = purge(&shard.db, holding.tenant).await?;
            print_stdout(&render_purge(org(&holding), report));
        }
    }
    Ok(())
}

async fn purge(db: &Database, tenant: TenantId) -> anyhow::Result<PurgeReport> {
    let uow = wiring::postgres::unit_of_work(db);
    purge_insights(
        &*uow,
        tenant,
        &operator(),
        PurgeCause::Operator,
        PURGE_BATCH,
    )
    .await
    .with_context(|| format!("purging the insights of tenant {tenant}; run it again to finish"))
}

/// The operator's half, as documented in `docs/ai.md`. Neither the key nor the address, which
/// may name a private host.
fn render_settings(ai: &AiConfig) -> String {
    if !ai.enabled {
        return "ai insights: off (ai.enabled)\n".into();
    }
    let transport = match ai.settings().encrypted_transport {
        true => "encrypted",
        false => "NOT encrypted (http://)",
    };
    let missing = match ai.missing(true, true) {
        missing if missing.is_empty() => "none".to_owned(),
        missing => missing.join(", "),
    };
    format!(
        "ai insights: on\n\
         provider: {}\n\
         transport: {transport}\n\
         models: text {}, pictures {}, text in pictures {}\n\
         missing settings: {missing}\n\
         limit: {} files a day per tenant\n",
        named(ai.provider_id.as_deref()),
        named(ai.models.chat.as_deref()),
        named(ai.models.vision.as_deref()),
        named(ai.models.ocr.as_deref()),
        ai.daily_files_per_tenant,
    )
}

fn named(value: Option<&str>) -> &str {
    value.unwrap_or("none")
}

/// One line: the consent, and the use of the last days.
fn render_tenant(org: &str, status: &AiStatus) -> String {
    let mut line = format!("tenant {org}: {}", consent(status));
    let files: u64 = status.usage.iter().map(|d| d.files).sum();
    let input: u64 = status.usage.iter().map(|d| d.tokens.input).sum();
    let output: u64 = status.usage.iter().map(|d| d.tokens.output).sum();
    let _ = writeln!(
        line,
        "; {files} files, {input} tokens sent and {output} received in {USAGE_DAYS} days"
    );
    line
}

fn consent(status: &AiStatus) -> String {
    let Some(consent) = &status.consent else {
        return "no consent".into();
    };
    if let Some(withdrawal) = &consent.withdrawn {
        return format!("consent withdrawn {}", at(Some(withdrawal.at)));
    }
    let given = at(Some(consent.given_at));
    let provider = consent.provider.id.as_str();
    match status.state {
        Some(ConsentState::InForce) => format!("consent in force since {given}"),
        Some(_) => format!("consent of {given} lapsed: given for another provider or notice"),
        None => format!("consented to {provider} {given}"),
    }
}

/// One line per operation. A failure is named by its class and status, never by an answer.
fn render_check(
    ai: &AiConfig,
    operation: ModelOperation,
    outcome: &Result<(), GatewayError>,
    took: Duration,
) -> String {
    let models = &ai.models;
    let (what, model) = match operation {
        ModelOperation::DescribeText => ("text", &models.chat),
        ModelOperation::DescribePicture => ("pictures", &models.vision),
        ModelOperation::Transcribe => ("text in pictures", &models.ocr),
        ModelOperation::Embed => ("embeddings", &None),
    };
    let model = named(model.as_deref());
    let took = took.as_millis();
    match outcome {
        Ok(()) => format!("{what} ({model}): answered in {took} ms\n"),
        Err(GatewayError::NotConfigured(_)) => format!("{what}: not configured\n"),
        Err(err) => format!("{what} ({model}): FAILED after {took} ms: {err}\n"),
    }
}

fn render_purge(org: &str, report: PurgeReport) -> String {
    format!(
        "tenant {org}: {} insights purged ({} with a summary)\n",
        report.records, report.documents
    )
}

#[allow(clippy::print_stdout, reason = "the command's output")]
fn print_stdout(text: &str) {
    print!("{text}");
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rustdrive_application::ports::AiDailyUsage;
    use rustdrive_application::ports::model_gateway::TokenUsage;
    use rustdrive_domain::{
        AiConsent, AiProvider, AiProviderId, NoticeHash, SubjectId, Withdrawal,
    };
    use time::macros::{date, datetime};
    use uuid::Uuid;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: AiCommand,
    }

    fn parse(args: &[&str]) -> Result<AiCommand, clap::Error> {
        Cli::try_parse_from(std::iter::once("ai").chain(args.iter().copied())).map(|c| c.command)
    }

    fn config() -> AiConfig {
        let mut ai = AiConfig {
            enabled: true,
            base_url: Some("https://private-host.example.com/v1".into()),
            api_key: Some("sk-not-a-real-key".to_owned().into()),
            provider_id: Some("example".into()),
            provider_notice: Some("Run by Example.".into()),
            ..AiConfig::default()
        };
        ai.models.chat = Some("chat-v1".into());
        ai.models.vision = Some("vision-v1".into());
        ai.models.ocr = Some("ocr-v1".into());
        ai
    }

    fn status(state: Option<ConsentState>, consent: Option<AiConsent>) -> AiStatus {
        let day = |day, files| AiDailyUsage {
            day,
            files,
            tokens: TokenUsage {
                input: 100,
                output: 7,
            },
        };
        AiStatus {
            provider: None,
            notice: String::new(),
            encrypted_transport: true,
            consent,
            state,
            daily_files: 500,
            usage: vec![day(date!(2026 - 12 - 21), 2), day(date!(2026 - 12 - 22), 3)],
        }
    }

    fn given() -> AiConsent {
        AiConsent {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            provider: AiProvider {
                id: AiProviderId::parse("example").unwrap(),
                notice: NoticeHash::of("Run by Example."),
            },
            given_by: SubjectId::new("ada"),
            given_at: datetime!(2026-12-20 10:00 UTC),
            withdrawn: None,
            lapsed_at: None,
        }
    }

    #[test]
    fn purge_takes_an_optional_tenant() {
        let AiCommand::Purge(args) = parse(&["purge", "--tenant", "org-a"]).unwrap() else {
            panic!("not a purge");
        };
        assert_eq!(args.tenant.as_deref(), Some("org-a"));
        let all = parse(&["purge"]).unwrap();
        assert!(matches!(all, AiCommand::Purge(PurgeArgs { tenant: None })));
        assert!(parse(&["purge", "--all"]).is_err());
        assert!(matches!(parse(&["status"]).unwrap(), AiCommand::Status));
        assert!(matches!(parse(&["check"]).unwrap(), AiCommand::Check));
    }

    #[test]
    fn the_settings_have_neither_the_key_nor_the_address() {
        let mut ai = config();
        assert_eq!(
            render_settings(&ai),
            "ai insights: on\n\
             provider: example\n\
             transport: encrypted\n\
             models: text chat-v1, pictures vision-v1, text in pictures ocr-v1\n\
             missing settings: none\n\
             limit: 500 files a day per tenant\n"
        );
        ai.base_url = Some("http://user:pass@private-host.example.com/v1".into());
        ai.api_key = None;
        let text = render_settings(&ai);
        assert!(text.contains("NOT encrypted"), "{text}");
        assert!(text.contains("missing settings: ai.api_key\n"), "{text}");
        assert!(!text.contains("private-host") && !text.contains("pass@"));
        ai.enabled = false;
        assert_eq!(render_settings(&ai), "ai insights: off (ai.enabled)\n");
    }

    #[test]
    fn a_tenants_line_has_its_consent_and_its_use() {
        let used = "; 5 files, 200 tokens sent and 14 received in 30 days\n";
        let line = |state, consent| {
            let line = render_tenant("org-a", &status(state, consent));
            let line = line.strip_prefix("tenant org-a: ").unwrap().to_owned();
            line.strip_suffix(used).unwrap().to_owned()
        };
        assert_eq!(line(None, None), "no consent");
        let on = "2026-12-20T10:00:00Z";
        let in_force = line(Some(ConsentState::InForce), Some(given()));
        assert_eq!(in_force, format!("consent in force since {on}"));
        let lapsed = line(Some(ConsentState::Lapsed), Some(given()));
        assert!(lapsed.starts_with(&format!("consent of {on} lapsed")));
        let off = line(None, Some(given()));
        assert_eq!(off, format!("consented to example {on}"));
        let mut withdrawn = given();
        withdrawn.withdrawn = Some(Withdrawal {
            by: SubjectId::new("ada"),
            at: datetime!(2026-12-21 10:00 UTC),
        });
        let withdrawn = line(None, Some(withdrawn));
        assert_eq!(withdrawn, "consent withdrawn 2026-12-21T10:00:00Z");
    }

    #[test]
    fn a_check_names_the_model_the_time_and_the_failure() {
        let line = |operation, outcome| {
            render_check(&config(), operation, &outcome, Duration::from_millis(812))
        };
        assert_eq!(
            line(ModelOperation::DescribeText, Ok(())),
            "text (chat-v1): answered in 812 ms\n"
        );
        let refused = Err(GatewayError::KeyRefused { status: 401 });
        assert!(is_failure(&refused));
        assert_eq!(
            line(ModelOperation::Transcribe, refused),
            "text in pictures (ocr-v1): FAILED after 812 ms: the model gateway refused the key \
             (status 401)\n"
        );
        let unused = Err(GatewayError::NotConfigured(ModelOperation::Embed));
        assert!(!is_failure(&unused));
        assert_eq!(
            line(ModelOperation::Embed, unused),
            "embeddings: not configured\n"
        );
    }

    #[test]
    fn a_purge_says_what_it_deleted() {
        let report = PurgeReport {
            records: 7,
            documents: 5,
        };
        assert_eq!(
            render_purge("org-a", report),
            "tenant org-a: 7 insights purged (5 with a summary)\n"
        );
    }
}
