//! `rustdrive admin tenant move|move-status|move-abort` (phase 8, decision T16, and phase 9,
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
//! Exit status: 0 when the move cut over (or the abort finished), 1 otherwise.

use std::fmt::Write as _;
use std::time::Duration;

use anyhow::bail;
use clap::Subcommand;
use rustdrive_application::ports::tenant_moves::{MoveMode, MoveStep, TenantMove};
use rustdrive_application::tenancy::moves::{MoveRequest, TenantMoves};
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
}

pub async fn run(config: &Config, command: MoveCommand) -> anyhow::Result<()> {
    let moves = wiring::moves::tenant_moves(config)?;
    match command {
        MoveCommand::Move {
            org,
            to,
            mode,
            verify,
            force,
        } => {
            let to = ShardId::parse(&to).map_err(|e| anyhow::anyhow!("--to: {e}"))?;
            let request = MoveRequest {
                mode: MoveModeRequest::parse(&mode)
                    .ok_or_else(|| anyhow::anyhow!("--mode {mode}"))?,
                verify: verify.as_deref().and_then(VerifyMode::parse),
                force,
            };
            start(&moves, &OrgId::new(org), &to, &request).await
        }
        MoveCommand::MoveStatus { org } => status(&moves, &OrgId::new(org)).await,
        MoveCommand::MoveAbort { org } => abort(&moves, &OrgId::new(org)).await,
    }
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
/// concurrency limit, and this command follows it.
fn deferred(m: &TenantMove) -> bool {
    m.mode == MoveMode::Online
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
    if let Some(due) = m.run_after.filter(|_| m.step == MoveStep::CleanupPending) {
        let _ = writeln!(out, "source rows kept until: {due}");
    }
    out
}

#[allow(clippy::print_stdout, reason = "the command prints its report")]
fn print_stdout(text: &str) {
    print!("{text}");
}
