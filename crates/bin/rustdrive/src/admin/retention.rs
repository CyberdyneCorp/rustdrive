//! `rustdrive admin retention status|recheck` and `rustdrive admin hold list` (change
//! `retention-legal-hold-worm`, R9, R18, R20; task 4.5). `status` says for every shard whether
//! automatic deletion would run; `hold list` prints an organization's legal holds; `recheck`
//! compares a restored database with an export of the audit log kept elsewhere and prints the
//! holds to place, extend and lift again, with the request that does it. They write nothing:
//! holds are placed and lifted through the API by a person with `drive.admin.legal_hold`.
//!
//! `recheck` exits 1 while there is something to do, so a restore script can stop on it.

use std::fmt::Write as _;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, anyhow, bail};
use clap::{Args, Subcommand};
use rustdrive_application::ports::HoldSummary;
use rustdrive_application::retention::operator::{self, ShardStatus};
use rustdrive_application::retention::recheck::{
    Act, ExportedEntry, HoldFinding, Recheck, Targets, Todo, recheck as compare,
};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{HoldTarget, MAX_HOLD_TARGETS, OrgId, Timestamp};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::catalog::{open_shards, tenant_database, tenant_database_url};
use super::quota::at;
use crate::config::Config;
use crate::wiring;

#[derive(Debug, Subcommand)]
pub enum RetentionCommand {
    /// Show for each shard whether automatic deletion would run, or why not.
    Status,
    /// Compare the legal holds in the database with an audit export kept elsewhere, after a
    /// restore. Prints what to place, extend and lift again; exits 1 when there is something.
    Recheck(RecheckArgs),
}

#[derive(Debug, Args)]
pub struct RecheckArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
    /// The export: the JSON Lines of `GET /v1/admin/audit/export`, made with
    /// `drive.admin.legal_hold`.
    #[arg(long, value_name = "FILE")]
    pub audit_export: PathBuf,
}

#[derive(Debug, Subcommand)]
pub enum HoldCommand {
    /// List an organization's legal holds, newest first.
    List(ListArgs),
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
    /// Lifted holds too.
    #[arg(long)]
    pub all: bool,
}

pub async fn run(config: &Config, command: RetentionCommand) -> anyhow::Result<()> {
    match command {
        RetentionCommand::Status => status(config).await,
        RetentionCommand::Recheck(args) => recheck(config, &args).await,
    }
}

pub async fn run_hold(config: &Config, command: HoldCommand) -> anyhow::Result<()> {
    let HoldCommand::List(args) = command;
    let org = OrgId::new(&args.tenant);
    let uow = wiring::postgres::unit_of_work(&tenant_database(config, &args.tenant).await?);
    let holds = operator::holds(&*uow, &org, !args.all).await;
    let holds = holds.map_err(|err| refused(err, &org))?;
    print_stdout(&render_holds(&org, &holds));
    Ok(())
}

async fn status(config: &Config) -> anyhow::Result<()> {
    let mut text = String::new();
    for shard in open_shards(config)? {
        let uow = wiring::postgres::unit_of_work(&shard.db);
        let switch = wiring::retention::automatic(config, &shard.db);
        let status = operator::status(&switch, &*uow).await;
        let status = status.with_context(|| format!("shard {} did not answer", shard.id))?;
        text.push_str(&render_status(shard.id.as_str(), &status));
    }
    print_stdout(&text);
    Ok(())
}

async fn recheck(config: &Config, args: &RecheckArgs) -> anyhow::Result<()> {
    let org = OrgId::new(&args.tenant);
    let export = read_export(&args.audit_export)?;
    let url = tenant_database_url(config, &args.tenant).await?;
    let log = wiring::audit::connect(Some(&url), 2)?;
    let uow = wiring::postgres::unit_of_work(&tenant_database(config, &args.tenant).await?);
    let report = compare(&*uow, &log, &org, &export).await;
    let report = report.map_err(|err| refused(err, &org))?;
    print_stdout(&render_recheck(&org, &report));
    match open(&report) {
        0 => Ok(()),
        n => bail!("{n} legal holds differ from the audit export"),
    }
}

/// The command's error for `err`: the reason alone for a refusal.
fn refused(err: AppError, org: &OrgId) -> anyhow::Error {
    match err.code() {
        ErrorCode::NotFound => anyhow!("no tenant for organization `{}`", org.as_str()),
        ErrorCode::InvalidRequest => anyhow!("{}", err.detail()),
        _ => anyhow::Error::from(err).context("retention command"),
    }
}

/// One line of the export.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    seq: i64,
    prev_hash: String,
    entry_hash: String,
    actor: Option<String>,
    action: String,
    payload: Map<String, Value>,
    #[serde(with = "time::serde::rfc3339")]
    at: Timestamp,
}

/// Reads the whole export; a line that is no entry, as the last of a cut-off download, fails.
fn read_export(path: &Path) -> anyhow::Result<Vec<ExportedEntry>> {
    let shown = path.display();
    let file = std::fs::File::open(path).with_context(|| format!("opening {shown}"))?;
    let lines = std::io::BufReader::new(file).lines().enumerate();
    lines
        .map(|(i, line)| {
            let place = || format!("{shown}, line {}: not an audit entry", i + 1);
            parse_entry(&line.with_context(place)?).with_context(place)
        })
        .collect()
}

fn parse_entry(line: &str) -> anyhow::Result<ExportedEntry> {
    let line: Line = serde_json::from_str(line)?;
    Ok(ExportedEntry {
        seq: line.seq,
        prev_hash: hex::decode(&line.prev_hash)?,
        entry_hash: hex::decode(&line.entry_hash)?,
        actor: line.actor,
        action: line.action,
        payload: line.payload,
        at: line.at,
    })
}

fn render_status(shard: &str, status: &ShardStatus) -> String {
    let deletion = status.stopped.map_or_else(
        || "runs".into(),
        |why| format!("stopped ({})", why.as_str()),
    );
    format!(
        "shard {shard}: automatic deletion {deletion}, database time {}, {} active legal holds\n",
        at(Some(status.database_time)),
        status.active_holds,
    )
}

/// Names and reasons are quoted and escaped: people typed them.
fn render_holds(org: &OrgId, holds: &[HoldSummary]) -> String {
    if holds.is_empty() {
        return format!("tenant {}: no legal holds\n", org.as_str());
    }
    let mut out = String::new();
    for HoldSummary {
        hold,
        targets,
        derived,
    } in holds
    {
        let state = match &hold.release {
            None => "active".to_owned(),
            Some(r) => format!(
                "lifted {} by {} ({:?})",
                at(Some(r.at)),
                r.by.as_str(),
                r.reason
            ),
        };
        let _ = writeln!(
            out,
            "{}  {:?}  {state}\n  placed {} by {} ({:?}), {targets} targets and {derived} added \
             by moves",
            hold.id,
            hold.name,
            at(Some(hold.placed_at)),
            hold.placed_by.as_str(),
            hold.reason,
        );
    }
    out
}

/// Findings somebody has to act on.
fn open(report: &Recheck) -> usize {
    report.findings.iter().filter(|f| f.todo.is_open()).count()
}

fn render_recheck(org: &OrgId, report: &Recheck) -> String {
    let (first, last) = report.entries;
    let mut out = format!(
        "tenant {}: audit export entries {first} to {last}, until {}\n",
        org.as_str(),
        at(Some(report.until)),
    );
    for finding in &report.findings {
        out.push_str(&render_finding(finding));
    }
    if report.not_in_export > 0 {
        let _ = writeln!(
            out,
            "active holds the export does not name: {}",
            report.not_in_export
        );
    }
    if open(report) == 0 {
        out.push_str("nothing to do\n");
    }
    out
}

fn render_finding(finding: &HoldFinding) -> String {
    let name = finding.name.as_ref();
    let name = name.map_or_else(|| "(name not in the export)".into(), |n| format!("{n:?}"));
    let who = format!("{name} {}", finding.id);
    match &finding.todo {
        Todo::Place(targets) => {
            let placed = finding.placed.as_ref().map(act).unwrap_or_default();
            let mut out = format!("\nplace again: {who}{placed}\n");
            out.push_str(&render_targets(targets));
            for part in targets.present.chunks(MAX_HOLD_TARGETS) {
                let body = json!({
                    "name": finding.name,
                    "reason": finding.reason,
                    "targets": requested(part),
                });
                let _ = writeln!(out, "  POST /v1/admin/legal-holds {body}");
            }
            out
        }
        Todo::AddTargets(targets) => {
            let mut out = format!("\nadd targets: {who}\n");
            out.push_str(&render_targets(targets));
            for part in targets.present.chunks(MAX_HOLD_TARGETS) {
                let body = json!({ "targets": requested(part) });
                let path = format!("/v1/admin/legal-holds/{}/targets", finding.id);
                let _ = writeln!(out, "  POST {path} {body}");
            }
            out
        }
        Todo::Lift { lifted, reason } => {
            let body = json!({ "reason": reason, "confirmName": finding.name });
            let path = format!("/v1/admin/legal-holds/{}/release", finding.id);
            let lifted = act(lifted);
            format!("\nlift again: {who}{lifted}\n  POST {path} {body}\n")
        }
        Todo::Nothing { lifted } => {
            format!("\nplaced and lifted since: {who}{}\n", act(lifted))
        }
        Todo::Replaced => format!("\nplaced again already: {who}\n"),
    }
}

/// `, <time> by <whom>`.
fn act(act: &Act) -> String {
    let by = act.by.as_deref().unwrap_or("the system");
    format!(", {} by {by}", at(Some(act.at)))
}

fn render_targets(targets: &Targets) -> String {
    let mut out = String::new();
    for target in &targets.present {
        let _ = writeln!(out, "  {}", named(target));
    }
    for target in &targets.absent {
        let _ = writeln!(out, "  {} (not in this database)", named(target));
    }
    out
}

fn named(target: &HoldTarget) -> String {
    let kind = target.kind().as_str();
    match (target.node(), target.user()) {
        (None, Some(user)) => format!("{kind} {}", user.as_str()),
        (node, _) => format!("{kind} {}", node.map(|n| n.to_string()).unwrap_or_default()),
    }
}

/// Targets as the API takes them; a drive goes by its root folder.
fn requested(targets: &[HoldTarget]) -> Vec<Value> {
    let one = |target: &HoldTarget| match target.user() {
        Some(user) => json!({ "user": user.as_str() }),
        None => json!({ "nodeId": target.node().map(|n| n.to_string()) }),
    };
    targets.iter().map(one).collect()
}

#[allow(clippy::print_stdout, reason = "the command prints its report")]
fn print_stdout(text: &str) {
    print!("{text}");
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rustdrive_application::retention::Stopped;
    use rustdrive_domain::{NodeId, SubjectId};
    use time::macros::datetime;
    use uuid::Uuid;

    use super::*;

    #[derive(Debug, Parser)]
    enum Cli {
        #[command(subcommand)]
        Retention(RetentionCommand),
        #[command(subcommand)]
        Hold(HoldCommand),
    }

    fn parse(line: &str) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(format!("admin {line}").split(' '))
    }

    #[test]
    fn the_commands_name_their_tenant_and_export() {
        assert!(matches!(
            parse("retention status"),
            Ok(Cli::Retention(RetentionCommand::Status))
        ));
        let recheck = parse("retention recheck --tenant o --audit-export a.jsonl").unwrap();
        let Cli::Retention(RetentionCommand::Recheck(args)) = recheck else {
            panic!("{recheck:?}")
        };
        assert_eq!(args.audit_export, Path::new("a.jsonl"));
        let list = parse("hold list --tenant o --all").unwrap();
        assert!(matches!(list, Cli::Hold(HoldCommand::List(a)) if a.all));
        for incomplete in [
            "retention recheck --tenant o",
            "retention recheck --audit-export a.jsonl",
            "hold list",
            // The command line lifts no hold (R9).
            "hold lift --tenant o",
        ] {
            assert!(parse(incomplete).is_err(), "{incomplete}");
        }
    }

    #[test]
    fn the_status_names_why_deletion_is_stopped() {
        let status = ShardStatus {
            stopped: None,
            database_time: datetime!(2026-12-16 12:00 UTC),
            active_holds: 2,
        };
        assert_eq!(
            render_status("s0", &status),
            "shard s0: automatic deletion runs, database time 2026-12-16T12:00:00Z, \
             2 active legal holds\n"
        );
        let paused = ShardStatus {
            stopped: Some(Stopped::Paused),
            ..status
        };
        assert!(render_status("s1", &paused).contains("automatic deletion stopped (paused)"));
    }

    fn report(todo: Todo) -> Recheck {
        Recheck {
            entries: (1, 9),
            until: datetime!(2026-12-16 12:00 UTC),
            findings: vec![HoldFinding {
                id: "h-1".into(),
                name: Some("Case\n7".into()),
                reason: Some("suit".into()),
                placed: Some(Act {
                    by: Some("counsel".into()),
                    at: datetime!(2026-12-15 12:00 UTC),
                }),
                todo,
            }],
            not_in_export: 0,
        }
    }

    #[test]
    fn a_lost_hold_is_printed_with_the_request_that_places_it() {
        let node = |n| NodeId::from_uuid(Uuid::from_u128(n));
        let report = report(Todo::Place(Targets {
            present: vec![
                HoldTarget::Drive(node(1)),
                HoldTarget::User(SubjectId::new("alice")),
            ],
            absent: vec![HoldTarget::File(node(2))],
        }));
        assert_eq!(open(&report), 1);
        assert_eq!(
            render_recheck(&OrgId::new("org-a"), &report),
            "tenant org-a: audit export entries 1 to 9, until 2026-12-16T12:00:00Z\n\
             \n\
             place again: \"Case\\n7\" h-1, 2026-12-15T12:00:00Z by counsel\n\
             \x20 drive 00000000-0000-0000-0000-000000000001\n\
             \x20 user alice\n\
             \x20 file 00000000-0000-0000-0000-000000000002 (not in this database)\n\
             \x20 POST /v1/admin/legal-holds {\"name\":\"Case\\n7\",\"reason\":\"suit\",\
             \"targets\":[{\"nodeId\":\"00000000-0000-0000-0000-000000000001\"},\
             {\"user\":\"alice\"}]}\n"
        );
    }

    #[test]
    fn a_hold_lifted_since_is_lifted_again_or_left() {
        let lifted = Act {
            by: Some("counsel".into()),
            at: datetime!(2026-12-16 11:00 UTC),
        };
        let org = OrgId::new("org-a");
        let lift = report(Todo::Lift {
            lifted: lifted.clone(),
            reason: "settled".into(),
        });
        let text = render_recheck(&org, &lift);
        assert!(text.contains("lift again: "), "{text}");
        assert!(text.contains("/h-1/release {\"confirmName\":"), "{text}");
        let nothing = report(Todo::Nothing { lifted });
        assert_eq!(open(&nothing), 0);
        assert!(render_recheck(&org, &nothing).ends_with("nothing to do\n"));
    }

    #[test]
    fn a_cut_off_export_is_refused_at_its_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let line = r#"{"seq":1,"prevHash":"00","entryHash":"0a","actor":null,"action":"x","target":null,"payload":{},"at":"2026-12-16T12:00:00Z"}"#;
        std::fs::write(&path, format!("{line}\n")).unwrap();
        assert_eq!(read_export(&path).unwrap()[0].entry_hash, [10]);
        std::fs::write(&path, format!("{line}\n{}", &line[..40])).unwrap();
        let err = format!("{:#}", read_export(&path).unwrap_err());
        assert!(err.contains("line 2: not an audit entry"), "{err}");
    }
}
