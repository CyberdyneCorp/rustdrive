//! The fake's retention policies and legal holds: enough of the server's rules for the screens
//! (a shortening needs its preview's token and waits, a lifted hold is final, unknown IDs are
//! not found). Folders have no tree here: a rule not set on one comes from the organization.

use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::{AdminCall, FakeAdmin, at, conflict, invalid, now, page_of};
use crate::remote::admin::types::{
    Applied, Due, Effective, HeldTarget, Hold, HoldChange, HoldOn, HoldTarget, Lifted, NewHold,
    Page, Policy, PolicyChange, PolicyOutcome, PolicyPreview, PolicyScope, Rules, Source,
    TrashPeriod, Waiting,
};
use crate::remote::fake::FakeRemote;
use crate::remote::{RemoteError, RemoteResult, Secret};

/// The demo's "Contracts" folder, which has a policy and a hold.
pub const CONTRACTS: Uuid = Uuid::from_u128(0x0195_f3a0_1111_7abc_8000_0000_0000_00c1);
/// A folder without a policy.
pub const REPORTS: Uuid = Uuid::from_u128(0x0195_f3a0_2222_7abc_8000_0000_0000_00c2);
/// A folder whose deletion for good has already started.
pub const HALF_GONE: Uuid = Uuid::from_u128(0x0195_f3a0_3333_7abc_8000_0000_0000_00c3);
const OFFER: Uuid = Uuid::from_u128(0x0195_f3a0_4444_7abc_8000_0000_0000_00c4);

const CASE: Uuid = Uuid::from_u128(0x0195_f3a0_5555_7abc_8000_0000_0000_00d1);
const AUDIT: Uuid = Uuid::from_u128(0x0195_f3a0_6666_7abc_8000_0000_0000_00d2);

/// The installation's trash period and the wait of a shortening.
const INSTALLATION_DAYS: u32 = 30;
const DELAY: Duration = Duration::hours(72);

#[derive(Debug, Clone)]
struct Stored {
    scope: PolicyScope,
    rules: Rules,
    waiting: Option<Waiting>,
}

#[derive(Debug, Default)]
pub(crate) struct FakeRetention {
    policies: Vec<Stored>,
    tokens: Vec<(String, PolicyScope, Rules)>,
    issued: u32,
    /// Newest first.
    holds: Vec<(Hold, Vec<HeldTarget>)>,
}

/// A policy in the demo's organization, a folder with its own and a waiting change, and two
/// holds, one of them lifted.
pub(super) fn fill(admin: &mut FakeAdmin) {
    let folder = Rules {
        keep_last: Some(50),
        ..Rules::default()
    };
    let waiting = Waiting {
        rules: Rules {
            trash: Some(TrashPeriod::Days(7)),
            ..folder
        },
        effective_at: at(3 * 24 * 60),
        by: "dana".into(),
    };
    let organization = Rules {
        trash: Some(TrashPeriod::Days(90)),
        keep_last: None,
        keep_days: Some(365),
    };
    admin.retention.policies = vec![
        Stored {
            scope: PolicyScope::Organization,
            rules: organization,
            waiting: None,
        },
        Stored {
            scope: PolicyScope::Folder(CONTRACTS),
            rules: folder,
            waiting: Some(waiting),
        },
    ];
    let active = hold(CASE, "Case 2026-114", "Dispute with a supplier", 60);
    let mut old = hold(AUDIT, "Audit 2025", "Yearly audit", -30 * 24 * 60);
    old.lifted = Some(Lifted {
        by: "erin".into(),
        at: at(0),
        reason: "The audit is closed".into(),
    });
    let mut moved = held("file", OFFER.to_string(), 120);
    moved.moved = true;
    moved.added_by = Some("bob".into());
    let targets = vec![
        held("folder", CONTRACTS.to_string(), 60),
        held("user", "bob".into(), 60),
        moved,
    ];
    let old_targets = vec![held("folder", REPORTS.to_string(), -30 * 24 * 60)];
    admin.retention.holds = vec![counted(active, targets), counted(old, old_targets)];
}

fn hold(id: Uuid, name: &str, reason: &str, minutes: i64) -> Hold {
    Hold {
        id,
        name: name.into(),
        reason: reason.into(),
        placed_by: "erin".into(),
        placed_at: at(minutes),
        lifted: None,
        targets: 0,
        moved: 0,
    }
}

fn held(kind: &'static str, id: String, minutes: i64) -> HeldTarget {
    HeldTarget {
        target: HoldTarget { kind, id },
        moved: false,
        added_by: Some("erin".into()),
        added_at: at(minutes),
    }
}

/// `hold` with its counts taken from `targets`.
fn counted(mut hold: Hold, targets: Vec<HeldTarget>) -> (Hold, Vec<HeldTarget>) {
    let moved = targets.iter().filter(|t| t.moved).count();
    hold.moved = moved as u64;
    hold.targets = (targets.len() - moved) as u64;
    (hold, targets)
}

/// The kind of a node the fake knows.
fn kind_of(node: Uuid) -> RemoteResult<&'static str> {
    match node {
        CONTRACTS | REPORTS | HALF_GONE => Ok("folder"),
        OFFER => Ok("file"),
        _ => Err(RemoteError::NotFound),
    }
}

fn resolve(on: &HoldOn) -> RemoteResult<HoldTarget> {
    Ok(match on {
        HoldOn::Node(id) => HoldTarget {
            kind: kind_of(*id)?,
            id: id.to_string(),
        },
        HoldOn::Drive(id) => HoldTarget {
            kind: "drive",
            id: id.to_string(),
        },
        HoldOn::User(subject) if subject == "nobody" => {
            return Err(invalid("the user never signed in to this organization"));
        }
        HoldOn::User(subject) => HoldTarget {
            kind: "user",
            id: subject.clone(),
        },
    })
}

/// Whether a limit of `after` ends sooner than one of `before`; `None` is no limit.
fn sooner(before: Option<u32>, after: Option<u32>) -> bool {
    after.is_some_and(|after| before.is_none_or(|before| after < before))
}

fn days(period: TrashPeriod) -> Option<u32> {
    match period {
        TrashPeriod::Days(days) => Some(days),
        TrashPeriod::Forever => None,
    }
}

fn shortens(before: &Effective, after: &Effective) -> bool {
    let value = |rule: Option<Applied<u32>>| rule.map(|rule| rule.value);
    sooner(days(before.trash.value), days(after.trash.value))
        || sooner(value(before.keep_last), value(after.keep_last))
        || sooner(value(before.keep_days), value(after.keep_days))
}

impl FakeRetention {
    fn rules(&self, scope: PolicyScope) -> Rules {
        let found = self.policies.iter().find(|p| p.scope == scope);
        found.map(|p| p.rules).unwrap_or_default()
    }

    /// What applies in `scope` were its own rules `own`.
    fn effective(&self, scope: PolicyScope, own: Rules) -> Effective {
        let organization = match scope {
            PolicyScope::Organization => own,
            PolicyScope::Folder(_) => self.rules(PolicyScope::Organization),
        };
        let upper = Source::Policy(PolicyScope::Organization);
        let pick = |own: Option<u32>, organization: Option<u32>| {
            let here = own.map(|value| (value, Source::Policy(scope)));
            here.or(organization.map(|value| (value, upper)))
                .map(|(value, source)| Applied { value, source })
        };
        let here = own.trash.map(|value| (value, Source::Policy(scope)));
        let (value, source) = here
            .or(organization.trash.map(|value| (value, upper)))
            .unwrap_or((TrashPeriod::Days(INSTALLATION_DAYS), Source::Installation));
        Effective {
            trash: Applied { value, source },
            keep_last: pick(own.keep_last, organization.keep_last),
            keep_days: pick(own.keep_days, organization.keep_days),
        }
    }

    fn policy(&self, scope: PolicyScope) -> Policy {
        let rules = self.rules(scope);
        let stored = self.policies.iter().find(|p| p.scope == scope);
        Policy {
            scope,
            rules,
            waiting: stored.and_then(|p| p.waiting.clone()),
            effective: self.effective(scope, rules),
        }
    }

    fn preview(&mut self, scope: PolicyScope, rules: Rules) -> PolicyPreview {
        let current = self.policy(scope);
        let shortens = shortens(&current.effective, &self.effective(scope, rules));
        let token = shortens.then(|| {
            self.issued += 1;
            let token = format!("preview-{}", self.issued);
            self.tokens.push((token.clone(), scope, rules));
            token
        });
        PolicyPreview {
            current,
            shortens,
            effective_at: if shortens { now() + DELAY } else { now() },
            due: Due {
                trashed_items: 12,
                trashed_bytes: 3 << 30,
                versions: 140,
                version_bytes: 5 << 30,
            },
            expires_at: token.is_some().then(|| now() + Duration::minutes(10)),
            token: token.map(Secret::new),
        }
    }

    fn put(&mut self, change: &PolicyChange) -> PolicyOutcome {
        let PolicyChange { scope, rules, .. } = *change;
        let before = self.policy(scope);
        let waits = shortens(&before.effective, &self.effective(scope, rules));
        let token = change.token.as_ref().map(Secret::expose);
        let confirmed = |(known, s, r): &(String, PolicyScope, Rules)| {
            Some(known.as_str()) == token && (*s, *r) == (scope, rules)
        };
        if waits && !self.tokens.iter().any(confirmed) {
            return PolicyOutcome::PreviewAgain;
        }
        self.tokens.clear();
        self.policies.retain(|p| p.scope != scope);
        self.policies.push(Stored {
            scope,
            rules: if waits { before.rules } else { rules },
            waiting: waits.then(|| Waiting {
                rules,
                effective_at: now() + DELAY,
                by: "you".into(),
            }),
        });
        self.policies.sort_by_key(|p| match p.scope {
            PolicyScope::Organization => None,
            PolicyScope::Folder(id) => Some(id),
        });
        PolicyOutcome::Stored(Box::new(self.policy(scope)))
    }

    fn extend(
        &mut self,
        id: Uuid,
        asked: &[HoldOn],
        time: OffsetDateTime,
    ) -> RemoteResult<HoldChange> {
        let resolved: Vec<HoldTarget> = asked.iter().map(resolve).collect::<RemoteResult<_>>()?;
        let found = self.holds.iter_mut().find(|(hold, _)| hold.id == id);
        let (hold, targets) = found.ok_or(RemoteError::NotFound)?;
        if hold.lifted.is_some() {
            return Err(conflict("the legal hold is lifted already"));
        }
        let mut added = Vec::new();
        for target in resolved {
            if targets.iter().all(|held| held.target != target) {
                targets.push(HeldTarget {
                    target: target.clone(),
                    moved: false,
                    added_by: Some("you".into()),
                    added_at: time,
                });
                added.push(target);
            }
        }
        hold.targets += added.len() as u64;
        let half_gone = HALF_GONE.to_string();
        Ok(HoldChange {
            hold: hold.clone(),
            added: added.len(),
            partly_deleted: added.into_iter().filter(|t| t.id == half_gone).collect(),
        })
    }
}

impl FakeRemote {
    /// Forgets every preview, as another policy change or the time does (tests).
    pub fn expire_previews(&self) {
        self.lock().admin.retention.tokens.clear();
    }

    /// The legal holds, newest first (tests).
    pub fn holds(&self) -> Vec<Hold> {
        let inner = self.lock();
        let holds = inner.admin.retention.holds.iter();
        holds.map(|(hold, _)| hold.clone()).collect()
    }

    /// `scope`'s policy as the fake holds it (tests).
    pub fn policy_of(&self, scope: PolicyScope) -> Policy {
        self.lock().admin.retention.policy(scope)
    }

    pub(super) fn retention_policies(&self) -> RemoteResult<Vec<Policy>> {
        let inner = self.admin(AdminCall::ListPolicies)?;
        let retention = &inner.admin.retention;
        let scopes = retention.policies.iter().map(|p| p.scope);
        Ok(scopes.map(|scope| retention.policy(scope)).collect())
    }

    pub(super) fn retention_policy(&self, scope: PolicyScope) -> RemoteResult<Policy> {
        let inner = self.admin(AdminCall::Policy(scope))?;
        if let PolicyScope::Folder(id) = scope
            && kind_of(id)? != "folder"
        {
            return Err(invalid("a policy is on a folder"));
        }
        Ok(inner.admin.retention.policy(scope))
    }

    pub(super) fn previewed(
        &self,
        scope: PolicyScope,
        rules: Rules,
    ) -> RemoteResult<PolicyPreview> {
        let mut inner = self.admin(AdminCall::PreviewPolicy(scope, rules))?;
        Ok(inner.admin.retention.preview(scope, rules))
    }

    pub(super) fn policy_put(&self, change: &PolicyChange) -> RemoteResult<PolicyOutcome> {
        let call = AdminCall::PutPolicy(change.scope, change.rules, change.token.is_some());
        Ok(self.admin(call)?.admin.retention.put(change))
    }

    pub(super) fn change_cancelled(&self, scope: PolicyScope) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::CancelPolicyChange(scope))?;
        let mut policies = inner.admin.retention.policies.iter_mut();
        let found = policies.find(|p| p.scope == scope);
        let waiting = found.and_then(|p| p.waiting.take());
        waiting.map(drop).ok_or(RemoteError::NotFound)
    }

    pub(super) fn held(&self, lifted: bool, page: Option<&str>) -> RemoteResult<Page<Hold>> {
        drop(self.admin(AdminCall::ListHolds(lifted))?);
        let mut holds = self.holds();
        holds.retain(|hold| lifted || hold.lifted.is_none());
        Ok(page_of(&holds, page))
    }

    pub(super) fn placed(&self, new: &NewHold) -> RemoteResult<HoldChange> {
        let mut inner = self.admin(AdminCall::PlaceHold(new.clone()))?;
        let id = inner.admin.id();
        let mut placed = hold(id, &new.name, &new.reason, 11 * 60);
        placed.placed_by = "you".into();
        let retention = &mut inner.admin.retention;
        retention.holds.insert(0, (placed, Vec::new()));
        let change = retention.extend(id, &new.targets, at(11 * 60));
        if change.is_err() {
            retention.holds.remove(0);
        }
        change
    }

    pub(super) fn held_targets(
        &self,
        id: Uuid,
        page: Option<&str>,
    ) -> RemoteResult<Page<HeldTarget>> {
        let inner = self.admin(AdminCall::HoldTargets(id))?;
        let found = inner.admin.retention.holds.iter().find(|(h, _)| h.id == id);
        let (_, targets) = found.ok_or(RemoteError::NotFound)?;
        Ok(page_of(targets, page))
    }

    pub(super) fn targets_added(&self, id: Uuid, targets: &[HoldOn]) -> RemoteResult<HoldChange> {
        let mut inner = self.admin(AdminCall::AddHoldTargets(id, targets.to_vec()))?;
        inner.admin.retention.extend(id, targets, at(11 * 60))
    }

    pub(super) fn lifted(&self, id: Uuid, name: &str, reason: String) -> RemoteResult<Hold> {
        let call = AdminCall::LiftHold {
            hold: id,
            name: name.to_owned(),
            reason: reason.clone(),
        };
        let mut inner = self.admin(call)?;
        let mut holds = inner.admin.retention.holds.iter_mut();
        let (hold, _) = holds
            .find(|(h, _)| h.id == id)
            .ok_or(RemoteError::NotFound)?;
        if hold.name != name {
            return Err(invalid(
                "the confirmation does not repeat the legal hold's name",
            ));
        }
        if hold.lifted.is_some() {
            return Err(conflict("the legal hold is lifted already"));
        }
        hold.lifted = Some(Lifted {
            by: "you".into(),
            at: at(11 * 60),
            reason,
        });
        Ok(hold.clone())
    }
}
