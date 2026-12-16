//! The recheck after a restore (retention R18): a database restored to a point before a hold was
//! placed has lost the hold, and the next purge could delete what it kept. [`recheck`] compares
//! the holds in the database with an export of the audit log kept elsewhere, which names every
//! hold, its targets and its release, and returns what to do to have them again. It changes
//! nothing: a person places and lifts holds.
//!
//! The export must join the database's own log, or holds could be missing from both unnoticed:
//! it has no gap, and its first entry is in the database or follows its last one. It must have
//! been made by someone who may see holds ([`crate::audit::admin::RESTRICTED`]).

use std::collections::{BTreeMap, BTreeSet};

use rustdrive_domain::{
    HeldTarget, HoldTarget, HoldTargetKind, NodeId, NodeKind, OrgId, SubjectId, TenantId, Timestamp,
};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::operator::{PAGE, all_holds, tenant_of};
use crate::audit::admin::RESTRICTED;
use crate::error::AppError;
use crate::ports::AuditLog;
use crate::ports::audit_log::AuditEntry;
use crate::ports::page::PageRequest;
use crate::uow::{Tx, UnitOfWork};

/// One line of `GET /v1/admin/audit/export`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportedEntry {
    pub seq: i64,
    pub prev_hash: Vec<u8>,
    pub entry_hash: Vec<u8>,
    pub actor: Option<String>,
    pub action: String,
    pub payload: Map<String, Value>,
    pub at: Timestamp,
}

/// What the export says of one hold, and what the database lacks of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldFinding {
    /// The hold's ID, as the log has it.
    pub id: String,
    /// `None`, like the reason and the placement, when the export starts after it was placed.
    pub name: Option<String>,
    pub reason: Option<String>,
    pub placed: Option<Act>,
    pub todo: Todo,
}

/// Who did something, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Act {
    pub by: Option<String>,
    pub at: Timestamp,
}

/// What brings the database to where the export ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Todo {
    /// The hold is missing: place it again on these targets.
    Place(Targets),
    /// The hold is there, without these targets.
    AddTargets(Targets),
    /// The hold is active here and was lifted later.
    Lift { lifted: Act, reason: String },
    /// The hold was placed and lifted after the restore point.
    Nothing { lifted: Act },
    /// The hold is missing, and has been placed again: active holds of its name and reason, with
    /// IDs of their own, are on every target that can be held.
    Replaced,
}

impl Todo {
    /// Whether somebody has to act.
    pub fn is_open(&self) -> bool {
        !matches!(self, Todo::Nothing { .. } | Todo::Replaced)
    }
}

/// Targets a hold should have.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Targets {
    /// A hold can be placed on them.
    pub present: Vec<HoldTarget>,
    /// The database has no such file, folder, drive or user (they came after the restore point),
    /// or a shortcut, which holds no content: placing a hold on them is refused.
    pub absent: Vec<HoldTarget>,
}

/// The outcome of a recheck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recheck {
    /// The export's first and last entries.
    pub entries: (i64, i64),
    pub until: Timestamp,
    /// Holds that differ, in the order of their first entry.
    pub findings: Vec<HoldFinding>,
    /// Active holds of the database that the export does not name: placed before it starts or
    /// after it ends.
    pub not_in_export: usize,
}

/// Compares the holds of `org`'s tenant with `export`.
///
/// Fails with `not_found` for an unknown organization, and `invalid_request` for an export that
/// is empty, has gaps or restricted entries, or does not join the tenant's log.
pub async fn recheck(
    uow: &dyn UnitOfWork,
    log: &dyn AuditLog,
    org: &OrgId,
    export: &[ExportedEntry],
) -> Result<Recheck, AppError> {
    let mut tx = uow.begin().await?;
    let tenant = tenant_of(tx.as_mut(), org).await?;
    let (first, last) = ensure_whole(export)?;
    ensure_joined(log, tenant, first).await?;

    let exported = replay(export)?;
    let stored = stored(tx.as_mut(), tenant).await?;
    let named: BTreeSet<&String> = exported.iter().map(|hold| &hold.id).collect();
    let unnamed = stored.iter().filter(|(id, _)| !named.contains(id));
    let unnamed: Vec<&Stored> = unnamed.map(|(_, s)| s).filter(|s| s.active).collect();
    let mut findings = Vec::new();
    for hold in &exported {
        let todo = match stored.get(&hold.id) {
            Some(here) => differs(tx.as_mut(), tenant, hold, here).await?,
            None => Some(missing(tx.as_mut(), tenant, hold, &unnamed).await?),
        };
        if let Some(todo) = todo {
            findings.push(HoldFinding {
                id: hold.id.clone(),
                name: hold.name.clone(),
                reason: hold.reason.clone(),
                placed: hold.placed.clone(),
                todo,
            });
        }
    }
    Ok(Recheck {
        entries: (first.seq, last.seq),
        until: last.at,
        findings,
        not_in_export: unnamed.len(),
    })
}

/// The first and last entries of an export without gaps or restricted entries.
fn ensure_whole(export: &[ExportedEntry]) -> Result<(&ExportedEntry, &ExportedEntry), AppError> {
    let (Some(first), Some(last)) = (export.first(), export.last()) else {
        return Err(AppError::invalid("the audit export is empty"));
    };
    let broken = export
        .windows(2)
        .find(|pair| pair[1].seq != pair[0].seq + 1 || pair[1].prev_hash != pair[0].entry_hash);
    if let Some(pair) = broken {
        return Err(AppError::invalid(format!(
            "the audit export is broken after entry {}: entry {} does not follow it",
            pair[0].seq, pair[1].seq
        )));
    }
    let restricted = export.iter().filter(|e| e.action == RESTRICTED).count();
    if restricted > 0 {
        return Err(AppError::invalid(format!(
            "{restricted} entries of the audit export are restricted: it was made without \
             drive.admin.legal_hold and does not say what the holds are; export it with that \
             permission"
        )));
    }
    Ok((first, last))
}

/// Fails unless the export continues the tenant's log, from an entry both have or from the end
/// of the database's.
async fn ensure_joined(
    log: &dyn AuditLog,
    tenant: TenantId,
    first: &ExportedEntry,
) -> Result<(), AppError> {
    let joined = match entry(log, tenant, first.seq).await? {
        Some(known) => known.entry_hash == first.entry_hash,
        None if first.seq == 1 => true,
        None => entry(log, tenant, first.seq - 1)
            .await?
            .is_some_and(|before| before.entry_hash == first.prev_hash),
    };
    if joined {
        return Ok(());
    }
    Err(AppError::invalid(format!(
        "entry {} of the audit export does not join this organization's audit log: the export is \
         another organization's, or starts after the restore point; use one that starts earlier",
        first.seq
    )))
}

async fn entry(
    log: &dyn AuditLog,
    tenant: TenantId,
    seq: i64,
) -> Result<Option<AuditEntry>, AppError> {
    let page = log.entries(tenant, seq, &PageRequest::first(1)).await?;
    Ok(page.items.into_iter().find(|found| found.seq == seq))
}

/// A hold as the export's entries leave it.
#[derive(Debug, Default)]
struct Exported {
    id: String,
    name: Option<String>,
    reason: Option<String>,
    placed: Option<Act>,
    targets: BTreeSet<HoldTarget>,
    lifted: Option<(Act, String)>,
}

/// Every hold the export names, by its first entry.
fn replay(export: &[ExportedEntry]) -> Result<Vec<Exported>, AppError> {
    let mut holds: Vec<Exported> = Vec::new();
    let mut places: BTreeMap<String, usize> = BTreeMap::new();
    for entry in export {
        if !entry.action.starts_with("legal_hold.") {
            continue;
        }
        let id = text(entry, "hold")?;
        let place = *places.entry(id.clone()).or_insert(holds.len());
        if place == holds.len() {
            holds.push(Exported {
                id,
                ..Exported::default()
            });
        }
        apply(&mut holds[place], entry)?;
    }
    Ok(holds)
}

fn apply(hold: &mut Exported, entry: &ExportedEntry) -> Result<(), AppError> {
    let act = Act {
        by: entry.actor.clone(),
        at: entry.at,
    };
    match entry.action.as_str() {
        "legal_hold.placed" => {
            hold.name = Some(text(entry, "name")?);
            hold.reason = Some(text(entry, "reason")?);
            hold.placed = Some(act);
            hold.targets.extend(targets(entry, "targets")?);
        }
        "legal_hold.changed" => hold.targets.extend(targets(entry, "added")?),
        "legal_hold.released" => hold.lifted = Some((act, text(entry, "reason")?)),
        // A newer release's: skipping it could hide a target.
        other => {
            return Err(AppError::invalid(format!(
                "entry {} of the audit export is a `{other}`, which this version does not know",
                entry.seq
            )));
        }
    }
    Ok(())
}

fn unreadable(entry: &ExportedEntry) -> AppError {
    AppError::invalid(format!(
        "entry {} of the audit export (`{}`) is not readable",
        entry.seq, entry.action
    ))
}

fn text(entry: &ExportedEntry, field: &str) -> Result<String, AppError> {
    let value = entry.payload.get(field).and_then(Value::as_str);
    Ok(value.ok_or_else(|| unreadable(entry))?.to_owned())
}

fn targets(entry: &ExportedEntry, field: &str) -> Result<Vec<HoldTarget>, AppError> {
    let listed = entry.payload.get(field).and_then(Value::as_array);
    let listed = listed.ok_or_else(|| unreadable(entry))?;
    let parsed = listed.iter().map(target).collect::<Option<_>>();
    parsed.ok_or_else(|| unreadable(entry))
}

/// A target as `legal_hold.placed` and `legal_hold.changed` carry it.
fn target(value: &Value) -> Option<HoldTarget> {
    let id = value.get("id")?.as_str()?;
    let node = || Uuid::parse_str(id).ok().map(NodeId::from_uuid);
    match HoldTargetKind::parse(value.get("kind")?.as_str()?)? {
        HoldTargetKind::File => node().map(HoldTarget::File),
        HoldTargetKind::Folder => node().map(HoldTarget::Folder),
        HoldTargetKind::Drive => node().map(HoldTarget::Drive),
        HoldTargetKind::User => Some(HoldTarget::User(SubjectId::new(id))),
    }
}

/// A hold of the database.
struct Stored {
    active: bool,
    name: String,
    reason: String,
    targets: BTreeSet<HoldTarget>,
}

async fn stored(tx: &mut dyn Tx, tenant: TenantId) -> Result<BTreeMap<String, Stored>, AppError> {
    let mut stored = BTreeMap::new();
    for summary in all_holds(tx, tenant, false).await? {
        let mut targets = BTreeSet::new();
        let mut next = Some(PageRequest::first(PAGE));
        while let Some(page) = next {
            let id = summary.hold.id;
            let found = tx.legal_holds().targets(tenant, id, &page).await?;
            let held = found.items.into_iter();
            targets.extend(held.map(|held: HeldTarget| held.target));
            next = found.next.map(|cursor| PageRequest::after(cursor, PAGE));
        }
        let hold = summary.hold;
        let here = Stored {
            active: hold.is_active(),
            name: hold.name,
            reason: hold.reason,
            targets,
        };
        stored.insert(hold.id.to_string(), here);
    }
    Ok(stored)
}

/// What the database lacks of `hold`, which it has, if anything. A hold lifted here and active
/// in the export was lifted after the export was made.
async fn differs(
    tx: &mut dyn Tx,
    tenant: TenantId,
    hold: &Exported,
    here: &Stored,
) -> Result<Option<Todo>, AppError> {
    if !here.active {
        return Ok(None);
    }
    if let Some((lifted, reason)) = hold.lifted.clone() {
        return Ok(Some(Todo::Lift { lifted, reason }));
    }
    let lacking = hold.targets.difference(&here.targets).cloned().collect();
    let lacking = sorted(tx, tenant, &lacking).await?;
    Ok((lacking != Targets::default()).then_some(Todo::AddTargets(lacking)))
}

/// What to do about `hold`, which the database does not have. `unnamed` are the active holds the
/// export does not name: a lost hold placed again is one of them.
async fn missing(
    tx: &mut dyn Tx,
    tenant: TenantId,
    hold: &Exported,
    unnamed: &[&Stored],
) -> Result<Todo, AppError> {
    if let Some((lifted, _)) = hold.lifted.clone() {
        return Ok(Todo::Nothing { lifted });
    }
    let targets = sorted(tx, tenant, &hold.targets).await?;
    let same = |s: &&&Stored| {
        hold.name.as_ref() == Some(&s.name) && hold.reason.as_ref() == Some(&s.reason)
    };
    let again: Vec<_> = unnamed.iter().filter(same).collect();
    let is_held = |target: &HoldTarget| again.iter().any(|s| s.targets.contains(target));
    if !again.is_empty() && targets.present.iter().all(is_held) {
        return Ok(Todo::Replaced);
    }
    Ok(Todo::Place(targets))
}

/// Sorts `targets` by whether a hold can be placed on them.
async fn sorted(
    tx: &mut dyn Tx,
    tenant: TenantId,
    targets: &BTreeSet<HoldTarget>,
) -> Result<Targets, AppError> {
    let mut sorted = Targets::default();
    for target in targets {
        let present = match (target.node(), target.user()) {
            (Some(node), _) => {
                let node = tx.tree().get(tenant, node).await?;
                node.is_some_and(|n| !matches!(n.kind, NodeKind::Shortcut { .. }))
            }
            (None, Some(user)) => tx.members().find(tenant, user).await?.is_some(),
            (None, None) => false,
        };
        let list = if present {
            &mut sorted.present
        } else {
            &mut sorted.absent
        };
        list.push(target.clone());
    }
    Ok(sorted)
}

#[cfg(test)]
#[path = "recheck_tests.rs"]
mod tests;
