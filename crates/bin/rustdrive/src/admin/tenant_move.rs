//! `rustdrive admin tenant move|move-status|move-abort|move-release-source` (phase 8, decision T16, and phase 9,
//! L13; operators only, no tenant-facing interface reaches these).
//!
//! `move` checks and records the move, then runs it in this process until it rests: through
//! cut-over to `cleanup_pending` (the source rows wait for the retention, then the worker's
//! `tenants.mover` marks it `done`), or to `aborted`. `--mode` picks how (`auto`, the default:
//! online when the prerequisites probe passes, else fenced when its estimate fits
//! `move.max_fenced_seconds`; `online`; `fenced`) and `--verify` how an online move verifies
//! under the fence. An online move that waits on replication is followed here until it rests.
//! A node that already holds the move's lease keeps it; this command then reports where the
//! move stands. Interrupting the command leaves the move to be resumed by the worker once the
//! lease expires.
//!
//! `move-abort` records the abort and, when no other node holds the move, carries it out here.
//!
//! `move-release-source` releases the source rows an online move keeps after verification
//! pass 3 found tables that differ (phase 9, L15), once the operator repaired the destination:
//! the move then finishes and the source rows are purged after the retention.
//!
//! Exit status: 0 when the move cut over (or the abort finished), 1 otherwise.

use std::fmt::Write as _;
use std::time::Duration;

use anyhow::bail;
use clap::Subcommand;
use rustdrive_application::ports::tenant_moves::{MoveMode, MoveStep, TenantMove};
use rustdrive_application::tenancy::moves::{MoveRequest, TenantMoves, source_held};
use rustdrive_domain::OrgId;
use rustdrive_domain::shard::{MoveModeRequest, ShardId, VerifyMode};

use crate::config::Config;
use crate::wiring;

#[derive(Debug, Subcommand)]
pub enum MoveCommand {
    /// Move an organization's tenant to another shard (its writes pause while it is fenced).
    Move {
        #[arg(long)]
        org: String,
        /// The destination shard.
        #[arg(long)]
        to: String,
        /// `auto`: online when the prerequisites hold, else fenced when it fits
        /// `move.max_fenced_seconds`; `online`: refuse naming any missing prerequisite;
        /// `fenced`: copy under the fence.
        #[arg(long, default_value = "auto", value_parser = ["auto", "online", "fenced"])]
        mode: String,
        /// How an online move verifies under the fence (`incremental`, or `full`); by default
        /// `full` when it fits under a second, `incremental` otherwise.
        #[arg(long, value_parser = ["incremental", "full"])]
        verify: Option<String>,
        /// Move even when the estimate exceeds `move.max_fenced_seconds`.
        #[arg(long)]
        force: bool,
    },
    /// The organization's current or last move: step, timings and verification.
    MoveStatus {
        #[arg(long)]
        org: String,
    },
    /// Abort the organization's move; accepted until it is cutting over.
    MoveAbort {
        #[arg(long)]
        org: String,
    },
    /// Release the source rows the organization's last move keeps after verification found
    /// tables that differ (after repairing the destination).
    MoveReleaseSource {
        #[arg(long)]
        org: String,
    },
}

pub async fn run(config: &Config, command: MoveCommand) -> anyhow::Result<()> {
    let moves = || wiring::moves::tenant_moves(config);
    match command {
        MoveCommand::Move {
            org,
            to,
            mode,
            verify,
            force,
        } => {
            // Checked before anything connects.
            let to = destination(&to)?;
            let request = MoveRequest {
                mode: MoveModeRequest::parse(&mode)
                    .ok_or_else(|| anyhow::anyhow!("--mode {mode}"))?,
                verify: verify.as_deref().and_then(VerifyMode::parse),
                force,
            };
            start(&moves()?, &OrgId::new(org), &to, &request).await
        }
        MoveCommand::MoveStatus { org } => status(&moves()?, &OrgId::new(org)).await,
        MoveCommand::MoveAbort { org } => abort(&moves()?, &OrgId::new(org)).await,
        MoveCommand::MoveReleaseSource { org } => release(&moves()?, &OrgId::new(org)).await,
    }
}

fn destination(to: &str) -> anyhow::Result<ShardId> {
    ShardId::parse(to).map_err(|e| anyhow::anyhow!("--to: {e}"))
}

/// Who started a move: the operator's login, as the process sees it.
fn operator() -> String {
    let user = std::env::var("USER").unwrap_or_else(|_| "operator".to_owned());
    format!("cli:{user}")
}

async fn start(
    moves: &TenantMoves,
    org: &OrgId,
    to: &ShardId,
    request: &MoveRequest,
) -> anyhow::Result<()> {
    let started = moves.start_with(org, to, request, &operator()).await?;
    let how = match started.mode {
        MoveMode::Fenced => format!(
            "fenced, estimated fenced time {} s",
            started.estimate_seconds.unwrap_or_default()
        ),
        MoveMode::Online => format!("online, verified {}", started.verify_mode),
    };
    print_stdout(&format!(
        "move {} of {org}: {} -> {}, {how}\n",
        started.id, started.from, started.to
    ));
    let ended = drive(moves, &started).await?;
    print_stdout(&render(org, &ended));
    outcome(&ended)
}

async fn status(moves: &TenantMoves, org: &OrgId) -> anyhow::Result<()> {
    match moves.status(org).await? {
        Some(current) => print_stdout(&render(org, &current)),
        None => print_stdout(&format!("{org} has never moved\n")),
    }
    Ok(())
}

async fn abort(moves: &TenantMoves, org: &OrgId) -> anyhow::Result<()> {
    let requested = moves.abort(org, &operator()).await?;
    let ended = drive(moves, &requested).await?;
    print_stdout(&render(org, &ended));
    match ended.step {
        MoveStep::Aborted => Ok(()),
        _ => bail!("the abort is recorded; the node holding the move carries it out"),
    }
}

async fn release(moves: &TenantMoves, org: &OrgId) -> anyhow::Result<()> {
    let released = moves.release_source(org, &operator()).await?;
    print_stdout(&render(org, &released));
    print_stdout(&format!(
        "the rows of {org} on {} are released: the departed purge deletes them after the \
         retention\n",
        released.from
    ));
    Ok(())
}

/// Runs `m` here until it rests (following an online move while it waits on replication);
/// when another node holds it, the move as stored.
async fn drive(moves: &TenantMoves, m: &TenantMove) -> anyhow::Result<TenantMove> {
    let runner = moves.mover(TenantMoves::owner_id("cli"));
    let pause = moves.settings().online.recheck;
    loop {
        let current = match runner.drive(Some(m.id)).await? {
            Some(rested) => rested,
            None => moves
                .get(m.id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("move {} vanished from the catalog", m.id))?,
        };
        if !deferred(&current) {
            return Ok(current);
        }
        tokio::time::sleep(pause.min(Duration::from_secs(5))).await;
    }
}

/// An online move that rests before cut-over, held by no node: it waits on replication or a
/// concurrency limit, and this command follows it. An abort that keeps failing is not waiting
/// on replication: the command prints where the move stands and exits 1.
fn deferred(m: &TenantMove) -> bool {
    m.mode == MoveMode::Online
        && !m.abort_requested
        && m.lease_owner.is_none()
        && !m.step.is_finished()
        && m.step < MoveStep::CleanupPending
}

/// Exit 1 unless the move cut over.
fn outcome(m: &TenantMove) -> anyhow::Result<()> {
    match m.step {
        MoveStep::CleanupPending | MoveStep::Done => Ok(()),
        MoveStep::Aborted => bail!(
            "the move aborted: {}; the tenant stays on {}",
            m.error.as_deref().unwrap_or("no reason recorded"),
            m.from
        ),
        step => bail!("the move is at {step}, held by another node; follow it with move-status"),
    }
}

fn render(org: &OrgId, m: &TenantMove) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "move {} of {org}: {} -> {}", m.id, m.from, m.to);
    let _ = writeln!(out, "mode: {} (verify {})", m.mode, m.verify_mode);
    let _ = writeln!(out, "step: {}", m.step);
    if m.fence_attempts > 0 {
        let _ = writeln!(out, "fence attempts: {}", m.fence_attempts);
    }
    let _ = writeln!(out, "started: {} by {}", m.started_at, m.started_by);
    if let Some(fenced_at) = m.fenced_at {
        let until = m.finished_at.unwrap_or(m.step_started_at);
        let _ = writeln!(out, "fenced at: {fenced_at} (until {until} or later)");
    }
    if m.abort_requested && !m.step.is_finished() {
        let _ = writeln!(out, "abort requested");
    }
    if let Some(error) = &m.error {
        let _ = writeln!(out, "error: {error}");
    }
    if let Some(report) = &m.verification {
        let _ = writeln!(out, "verification: {report}");
    }
    if source_held(m) {
        let _ = writeln!(
            out,
            "source rows held: verification after cut-over found tables that differ; repair \
             the destination, then run move-release-source"
        );
    } else if let Some(due) = m.run_after.filter(|_| m.step == MoveStep::CleanupPending) {
        let _ = writeln!(out, "source rows kept until: {due}");
    }
    out
}

#[allow(clippy::print_stdout, reason = "the command prints its report")]
fn print_stdout(text: &str) {
    print!("{text}");
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rustdrive_application::ports::tenant_moves::MoveId;
    use rustdrive_domain::TenantId;
    use rustdrive_domain::shard::PlacementEpoch;
    use time::OffsetDateTime;
    use uuid::Uuid;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: MoveCommand,
    }

    fn parse(args: &[&str]) -> Result<MoveCommand, clap::Error> {
        Cli::try_parse_from(std::iter::once("tenant").chain(args.iter().copied()))
            .map(|cli| cli.command)
    }

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(seconds)
    }

    fn waiting() -> TenantMove {
        let now = time::OffsetDateTime::UNIX_EPOCH;
        TenantMove {
            id: MoveId(Uuid::from_u128(1)),
            tenant: TenantId::from_uuid(Uuid::from_u128(2)),
            from: ShardId::parse("s0").unwrap(),
            to: ShardId::parse("s1").unwrap(),
            from_epoch: PlacementEpoch::FIRST,
            mode: MoveMode::Online,
            verify_mode: VerifyMode::Incremental,
            step: MoveStep::Syncing,
            force: false,
            estimate_seconds: Some(1),
            fenced_at: None,
            verification: None,
            replication: None,
            fence_attempts: 0,
            error: None,
            abort_requested: false,
            lease_owner: None,
            started_by: "op".into(),
            started_at: now,
            step_started_at: now,
            run_after: None,
            finished_at: None,
        }
    }

    fn a_move(step: MoveStep) -> TenantMove {
        TenantMove {
            id: MoveId(Uuid::nil()),
            tenant: TenantId::from_uuid(Uuid::nil()),
            from: ShardId::single(),
            to: ShardId::parse("s1").unwrap(),
            from_epoch: PlacementEpoch(1),
            mode: MoveMode::Fenced,
            verify_mode: VerifyMode::Full,
            step,
            force: false,
            estimate_seconds: Some(1),
            fenced_at: None,
            verification: None,
            replication: None,
            fence_attempts: 0,
            error: None,
            abort_requested: false,
            lease_owner: None,
            started_by: "cli:ops".into(),
            started_at: at(0),
            step_started_at: at(5),
            run_after: None,
            finished_at: None,
        }
    }

    #[test]
    fn move_takes_an_organization_a_destination_and_force() {
        let parsed = parse(&["move", "--org", "acme", "--to", "s1", "--force"]).unwrap();
        assert!(matches!(
            parsed,
            MoveCommand::Move { org, to, force: true, .. } if org == "acme" && to == "s1"
        ));
        let parsed = parse(&["move", "--org", "acme", "--to", "s1"]).unwrap();
        assert!(matches!(parsed, MoveCommand::Move { force: false, .. }));
        assert!(
            parse(&["move", "--org", "acme"]).is_err(),
            "--to is required"
        );
        assert!(parse(&["move", "--to", "s1"]).is_err(), "--org is required");
    }

    #[test]
    fn status_and_abort_take_an_organization() {
        let status = parse(&["move-status", "--org", "acme"]).unwrap();
        assert!(matches!(status, MoveCommand::MoveStatus { org } if org == "acme"));
        let abort = parse(&["move-abort", "--org", "acme"]).unwrap();
        assert!(matches!(abort, MoveCommand::MoveAbort { org } if org == "acme"));
        assert!(parse(&["move-status"]).is_err());
        assert!(parse(&["move-abort", "--org", "acme", "--force"]).is_err());
    }

    #[test]
    fn the_destination_follows_the_shard_grammar() {
        assert_eq!(destination("s1").unwrap().as_str(), "s1");
        let refused = destination("S_1").unwrap_err().to_string();
        assert!(refused.starts_with("--to: "), "{refused}");
    }

    #[test]
    fn a_cut_over_move_shows_its_fence_verification_and_retention() {
        let mut m = a_move(MoveStep::CleanupPending);
        m.fenced_at = Some(at(10));
        m.finished_at = Some(at(40));
        m.verification = Some(serde_json::json!({ "tables": {} }));
        m.run_after = Some(at(86_400));
        let shown = render(&OrgId::new("acme"), &m);
        let lines: Vec<&str> = shown.lines().collect();
        assert_eq!(lines.len(), 7, "{shown}");
        assert_eq!(lines[0], format!("move {} of acme: s0 -> s1", Uuid::nil()));
        assert_eq!(lines[1], "mode: fenced (verify full)");
        assert_eq!(lines[2], "step: cleanup_pending");
        assert!(lines[3].starts_with("started: ") && lines[3].ends_with(" by cli:ops"));
        let fenced = format!("fenced at: {} (until {} or later)", at(10), at(40));
        assert_eq!(lines[4], fenced);
        assert_eq!(lines[5], r#"verification: {"tables":{}}"#);
        assert_eq!(lines[6], format!("source rows kept until: {}", at(86_400)));
        assert!(outcome(&m).is_ok());
        assert!(outcome(&a_move(MoveStep::Done)).is_ok());
    }

    #[test]
    fn a_pending_abort_and_its_reason_are_shown_until_it_finishes() {
        let mut m = a_move(MoveStep::Draining);
        m.abort_requested = true;
        m.error = Some("operator abort".into());
        let shown = render(&OrgId::new("acme"), &m);
        assert!(shown.contains("\nabort requested\n"), "{shown}");
        assert!(shown.contains("\nerror: operator abort\n"), "{shown}");
        assert!(!shown.contains("source rows kept"), "{shown}");
        let held = outcome(&m).unwrap_err().to_string();
        assert!(
            held.contains("at draining") && held.contains("move-status"),
            "{held}"
        );

        m.step = MoveStep::Aborted;
        let shown = render(&OrgId::new("acme"), &m);
        assert!(!shown.contains("abort requested"), "{shown}");
        let aborted = outcome(&m).unwrap_err().to_string();
        assert_eq!(
            aborted,
            "the move aborted: operator abort; the tenant stays on s0"
        );
    }

    #[test]
    fn an_abort_without_a_recorded_reason_says_so() {
        let aborted = outcome(&a_move(MoveStep::Aborted)).unwrap_err().to_string();
        assert!(aborted.contains("no reason recorded"), "{aborted}");
    }

    #[test]
    fn the_command_follows_an_online_move_only_while_it_waits_on_replication() {
        assert!(deferred(&waiting()));
        let held = TenantMove {
            lease_owner: Some("worker".into()),
            ..waiting()
        };
        assert!(!deferred(&held), "another node holds it");
        let fenced = TenantMove {
            mode: MoveMode::Fenced,
            ..waiting()
        };
        assert!(!deferred(&fenced));
        let cut_over = TenantMove {
            step: MoveStep::CleanupPending,
            ..waiting()
        };
        assert!(!deferred(&cut_over));
        let aborting = TenantMove {
            abort_requested: true,
            error: Some("aborted by operator".into()),
            ..waiting()
        };
        assert!(
            !deferred(&aborting),
            "an abort that keeps failing is reported, not followed forever"
        );
        assert!(outcome(&aborting).is_err(), "exit 1");
    }

    #[test]
    fn a_held_source_is_reported_with_its_release_command() {
        let held = TenantMove {
            step: MoveStep::CleanupPending,
            verification: Some(serde_json::json!({
                "post_verify": {"result": "mismatch", "tables": ["nodes"], "source_held": true},
            })),
            ..waiting()
        };
        let report = render(&OrgId::new("acme"), &held);
        assert!(report.contains("run move-release-source"), "{report}");
        assert!(!report.contains("source rows kept until"), "{report}");
    }
}
