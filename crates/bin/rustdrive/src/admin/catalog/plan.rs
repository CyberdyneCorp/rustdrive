//! Deriving the catalog from the shards (decision T21): which shard holds each tenant, and
//! which tenant each routing key belongs to. Pure: the commands read the shards and the
//! catalog, call [`plan`], and write or print what it decided.
//!
//! A shard's `tenant_residency` is the truth for ownership (T5). A tenant is placed on the one
//! shard where it is `active`; with none `active` and one `fenced` (a move between fence and
//! cut-over), on the fenced one as `moving`. Two shards claiming it is never resolved by a
//! guess: the tenant keeps its placement (or gets one on the first claimant) at an epoch above
//! every claimant's. That stops request transactions on copies that are `active`
//! (`rustdrive_enter_tenant` refuses a placement epoch above the shard's), and nothing more: a
//! `fenced` copy still serves reads at any epoch, and shard-bound workers
//! (`rustdrive_gate_tenant`: jobs, blob GC, the audit writer) ignore epochs. The rebuild writes
//! only the catalog, so stopping them is the operator's step (backups.md: fence both copies, or
//! keep workers off the restored shard) until one copy is departed and the rebuild runs again.

use std::collections::{BTreeMap, BTreeSet};

use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementState, Residency, RouteKey, Shard, ShardId, ShardState,
};
use rustdrive_domain::{OrgId, TenantId};
use rustdrive_postgres::shard_admin::TenantHolding;

/// What one shard holds.
#[derive(Debug, Clone)]
pub struct ShardScan {
    pub shard: ShardId,
    pub holdings: Vec<TenantHolding>,
    pub routes: Vec<RouteKey>,
}

/// A tenant several shards claim, left unavailable to request transactions on `active` copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub tenant: TenantId,
    pub org: Option<OrgId>,
    pub shards: Vec<ShardId>,
    /// The placement's epoch: above every claimant's, so no `active` copy admits a request.
    pub epoch: PlacementEpoch,
}

/// What the catalog should hold, and what could not be decided.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub placements: Vec<Placement>,
    pub routes: Vec<RouteKey>,
    pub conflicts: Vec<Conflict>,
    /// Problems left as they are, one line each.
    pub issues: Vec<String>,
}

/// A shard's claim on a tenant: residency `active` or `fenced`.
#[derive(Debug, Clone)]
struct Claim<'a> {
    shard: &'a ShardId,
    holding: &'a TenantHolding,
}

/// Derives the catalog from `scans`, given the catalog's current `existing` placements.
pub fn plan(scans: &[ShardScan], existing: &[Placement]) -> Plan {
    let existing: BTreeMap<TenantId, &Placement> = existing.iter().map(|p| (p.tenant, p)).collect();
    let claims = claims_by_tenant(scans);
    let mut plan = Plan::default();
    for (tenant, claims) in &claims {
        plan.decide(*tenant, claims, existing.get(tenant).copied());
    }
    plan.drop_taken_identities(&existing);
    plan.report_unheld(&existing, &claims);
    plan.routes = plan.routes_from(scans, &claims);
    plan
}

fn claims_by_tenant(scans: &[ShardScan]) -> BTreeMap<TenantId, Vec<Claim<'_>>> {
    let mut claims: BTreeMap<TenantId, Vec<Claim<'_>>> = BTreeMap::new();
    for scan in scans {
        let held = scan
            .holdings
            .iter()
            .filter(|h| matches!(h.residency, Residency::Active | Residency::Fenced));
        for holding in held {
            claims.entry(holding.tenant).or_default().push(Claim {
                shard: &scan.shard,
                holding,
            });
        }
    }
    claims
}

/// The one claim that owns the tenant: the only `active` one, else a lone `fenced` one.
fn owner<'a, 'b>(claims: &'b [Claim<'a>]) -> Option<&'b Claim<'a>> {
    let mut active = claims
        .iter()
        .filter(|c| c.holding.residency == Residency::Active);
    match (active.next(), active.next()) {
        (Some(one), None) => Some(one),
        (Some(_), Some(_)) => None,
        (None, _) => match claims {
            [one] => Some(one),
            _ => None,
        },
    }
}

impl Plan {
    fn decide(&mut self, tenant: TenantId, claims: &[Claim<'_>], existing: Option<&Placement>) {
        match owner(claims) {
            Some(claim) => self.place(tenant, claim),
            None => self.mark_unavailable(tenant, claims, existing),
        }
    }

    fn place(&mut self, tenant: TenantId, claim: &Claim<'_>) {
        let holding = claim.holding;
        let (Some(org), Some(short_id)) = (&holding.org, &holding.short_id) else {
            self.issues.push(format!(
                "tenant {tenant}: shard {} holds it but has no tenants row; left as it is",
                claim.shard
            ));
            return;
        };
        let state = match holding.residency {
            Residency::Fenced => PlacementState::Moving,
            _ => PlacementState::Active,
        };
        self.placements.push(Placement {
            tenant,
            org: org.clone(),
            short_id: short_id.clone(),
            shard: claim.shard.clone(),
            epoch: holding.epoch,
            state,
        });
    }

    /// Several shards claim `tenant`: keep its placement (or place it on the first claimant)
    /// at an epoch no claimant holds, so no `active` copy admits a request transaction.
    fn mark_unavailable(
        &mut self,
        tenant: TenantId,
        claims: &[Claim<'_>],
        existing: Option<&Placement>,
    ) {
        let highest = claims.iter().map(|c| c.holding.epoch).max();
        let above = highest.unwrap_or(PlacementEpoch::FIRST).next();
        let epoch = existing.map_or(above, |p| p.epoch.max(above));
        let mut shards: Vec<ShardId> = claims.iter().map(|c| c.shard.clone()).collect();
        shards.sort();
        let base = existing
            .cloned()
            .or_else(|| first_placement(tenant, claims));
        self.conflicts.push(Conflict {
            tenant,
            org: base.as_ref().map(|p| p.org.clone()),
            shards,
            epoch,
        });
        match base {
            Some(base) => self.placements.push(Placement { epoch, ..base }),
            None => self.issues.push(format!(
                "tenant {tenant}: no claimant has a tenants row; no placement written"
            )),
        }
    }

    /// Drops placements whose organization or object-key prefix another tenant holds, in the
    /// catalog or on another shard: the catalog's unique keys would refuse them, and choosing
    /// one would be a guess.
    fn drop_taken_identities(&mut self, existing: &BTreeMap<TenantId, &Placement>) {
        let mut org_holders: BTreeMap<String, BTreeSet<TenantId>> = BTreeMap::new();
        let mut prefix_holders: BTreeMap<String, BTreeSet<TenantId>> = BTreeMap::new();
        let everyone = existing.values().copied().chain(self.placements.iter());
        for p in everyone {
            let org = org_holders.entry(p.org.as_str().to_owned()).or_default();
            org.insert(p.tenant);
            let prefix = prefix_holders.entry(p.short_id.clone()).or_default();
            prefix.insert(p.tenant);
        }
        let is_taken = |p: &Placement| {
            org_holders[p.org.as_str()].len() > 1 || prefix_holders[p.short_id.as_str()].len() > 1
        };
        let (taken, kept): (Vec<Placement>, Vec<Placement>) = std::mem::take(&mut self.placements)
            .into_iter()
            .partition(is_taken);
        self.placements = kept;
        self.issues.extend(taken.iter().map(|p| {
            format!(
                "tenant {} (org {}): its organization or object-key prefix belongs to another \
                 tenant; left as it is",
                p.tenant,
                p.org.as_str()
            )
        }));
    }

    /// Placements no scanned shard claims (except those still provisioning): left as they are.
    fn report_unheld(
        &mut self,
        existing: &BTreeMap<TenantId, &Placement>,
        claims: &BTreeMap<TenantId, Vec<Claim<'_>>>,
    ) {
        let unheld = existing
            .values()
            .filter(|p| p.state != PlacementState::Provisioning && !claims.contains_key(&p.tenant));
        for p in unheld {
            self.issues.push(format!(
                "tenant {} (org {}): placed on {} but no scanned shard holds it; left as it is",
                p.tenant,
                p.org.as_str(),
                p.shard
            ));
        }
    }

    /// The routing keys of every placed tenant, from the shards that hold it: its owner, or
    /// every claimant of a conflict. A key two tenants claim is reported and left out.
    fn routes_from(
        &mut self,
        scans: &[ShardScan],
        claims: &BTreeMap<TenantId, Vec<Claim<'_>>>,
    ) -> Vec<RouteKey> {
        let sources = self.key_sources(claims);
        let mut keys: BTreeMap<(&'static str, &str), BTreeSet<TenantId>> = BTreeMap::new();
        for scan in scans {
            let routes = scan.routes.iter().filter(|r| {
                sources
                    .get(&r.tenant)
                    .is_some_and(|s| s.contains(&scan.shard))
            });
            for route in routes {
                let entry = keys.entry((route.kind.as_str(), &route.key)).or_default();
                entry.insert(route.tenant);
            }
        }
        let mut routes = Vec::with_capacity(keys.len());
        for ((kind, key), tenants) in keys {
            let mut tenants = tenants.into_iter();
            match (tenants.next(), tenants.next()) {
                (Some(tenant), None) => routes.push(route(kind, key, tenant)),
                _ => self.issues.push(format!(
                    "routing key {kind} {key}: several tenants hold it; left out"
                )),
            }
        }
        routes
    }

    /// For each placed tenant, the shards whose keys count.
    fn key_sources<'a>(
        &self,
        claims: &'a BTreeMap<TenantId, Vec<Claim<'a>>>,
    ) -> BTreeMap<TenantId, BTreeSet<&'a ShardId>> {
        self.placements
            .iter()
            .filter_map(|p| {
                let claims = claims.get(&p.tenant)?;
                let shards = match owner(claims) {
                    Some(claim) => BTreeSet::from([claim.shard]),
                    None => claims.iter().map(|c| c.shard).collect(),
                };
                Some((p.tenant, shards))
            })
            .collect()
    }
}

fn first_placement(tenant: TenantId, claims: &[Claim<'_>]) -> Option<Placement> {
    let claim = claims.iter().min_by_key(|c| c.shard)?;
    Some(Placement {
        tenant,
        org: claim.holding.org.clone()?,
        short_id: claim.holding.short_id.clone()?,
        shard: claim.shard.clone(),
        epoch: claim.holding.epoch,
        state: PlacementState::Active,
    })
}

fn route(kind: &str, key: &str, tenant: TenantId) -> RouteKey {
    RouteKey {
        kind: rustdrive_domain::shard::RoutingKeyKind::parse(kind)
            .expect("kinds come from RoutingKeyKind::as_str"),
        key: key.to_owned(),
        tenant,
    }
}

/// The shards the catalog registers (other than retired ones) or places tenants on that are
/// not in `configured`.
pub fn unconfigured(
    registered: &[Shard],
    placements: &[Placement],
    configured: &BTreeSet<&ShardId>,
) -> BTreeSet<ShardId> {
    let live = registered
        .iter()
        .filter(|s| s.state != ShardState::Retired)
        .map(|s| &s.id);
    live.chain(placements.iter().map(|p| &p.shard))
        .filter(|id| !configured.contains(id))
        .cloned()
        .collect()
}

/// How the catalog differs from `plan`, one line each (`catalog reconcile`). Keys in `recent`
/// (reserved within the grace period) that no shard holds yet are not differences: their shard
/// commit may be in flight.
pub fn differences(
    plan: &Plan,
    placements: &[Placement],
    routes: &[RouteKey],
    recent: &[RouteKey],
) -> Vec<String> {
    let mut lines = placement_differences(plan, placements);
    lines.extend(route_differences(plan, routes, recent));
    for c in &plan.conflicts {
        lines.push(conflict_line(c));
    }
    lines.extend(plan.issues.iter().cloned());
    lines
}

fn placement_differences(plan: &Plan, placements: &[Placement]) -> Vec<String> {
    let current: BTreeMap<TenantId, &Placement> =
        placements.iter().map(|p| (p.tenant, p)).collect();
    plan.placements
        .iter()
        .filter_map(|want| {
            let describe = |p: &Placement| format!("{} epoch {} {}", p.shard, p.epoch.0, p.state);
            match current.get(&want.tenant) {
                None => Some(format!(
                    "tenant {} (org {}): no placement; the shards say {}",
                    want.tenant,
                    want.org.as_str(),
                    describe(want)
                )),
                Some(have)
                    if (&have.shard, have.epoch, have.state)
                        != (&want.shard, want.epoch, want.state) =>
                {
                    Some(format!(
                        "tenant {} (org {}): the catalog says {}; the shards say {}",
                        want.tenant,
                        want.org.as_str(),
                        describe(have),
                        describe(want)
                    ))
                }
                Some(_) => None,
            }
        })
        .collect()
}

type RouteIndex = BTreeMap<(&'static str, String), TenantId>;

fn route_index(routes: &[RouteKey]) -> RouteIndex {
    routes
        .iter()
        .map(|r| ((r.kind.as_str(), r.key.clone()), r.tenant))
        .collect()
}

/// The recently reserved keys no shard holds yet, as information lines (not differences).
pub fn pending_reservations(plan: &Plan, recent: &[RouteKey]) -> Vec<String> {
    let want = route_index(&plan.routes);
    recent
        .iter()
        .filter(|r| !want.contains_key(&(r.kind.as_str(), r.key.clone())))
        .map(|r| {
            format!(
                "routing key {} {}: reserved within the last hour, no shard holds it yet \
                 (tenant {}); not a difference",
                r.kind, r.key, r.tenant
            )
        })
        .collect()
}

fn route_differences(plan: &Plan, routes: &[RouteKey], recent: &[RouteKey]) -> Vec<String> {
    let (have, want) = (route_index(routes), route_index(&plan.routes));
    let recent = route_index(recent);
    let mut lines = Vec::new();
    for ((kind, key), tenant) in &want {
        match have.get(&(*kind, key.clone())) {
            None => lines.push(format!(
                "routing key {kind} {key}: missing (tenant {tenant})"
            )),
            Some(other) if other != tenant => lines.push(format!(
                "routing key {kind} {key}: points at tenant {other}; the shards say {tenant}"
            )),
            Some(_) => {}
        }
    }
    for ((kind, key), tenant) in &have {
        let id = (*kind, key.clone());
        if !want.contains_key(&id) && !recent.contains_key(&id) {
            lines.push(format!(
                "routing key {kind} {key}: no shard holds it (tenant {tenant})"
            ));
        }
    }
    lines
}

/// How a conflict is reported.
pub fn conflict_line(c: &Conflict) -> String {
    let shards: Vec<&str> = c.shards.iter().map(ShardId::as_str).collect();
    let org = c.org.as_ref().map_or("unknown", OrgId::as_str);
    format!(
        "conflict: tenant {} (org {org}) is claimed by shards {}; left unavailable at epoch {}",
        c.tenant,
        shards.join(", "),
        c.epoch.0
    )
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::shard::RoutingKeyKind;
    use uuid::Uuid;

    use super::*;

    fn shard(id: &str) -> ShardId {
        ShardId::parse(id).unwrap()
    }

    fn tenant(n: u128) -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(n))
    }

    fn holding(t: u128, residency: Residency, epoch: i64) -> TenantHolding {
        TenantHolding {
            tenant: tenant(t),
            residency,
            epoch: PlacementEpoch(epoch),
            org: Some(OrgId::new(format!("org-{t}"))),
            short_id: Some(format!("{t:012x}")),
        }
    }

    fn key(kind: RoutingKeyKind, key: &str, t: u128) -> RouteKey {
        RouteKey {
            kind,
            key: key.into(),
            tenant: tenant(t),
        }
    }

    fn scan(id: &str, holdings: Vec<TenantHolding>, routes: Vec<RouteKey>) -> ShardScan {
        ShardScan {
            shard: shard(id),
            holdings,
            routes,
        }
    }

    fn placed(plan: &Plan, t: u128) -> &Placement {
        plan.placements
            .iter()
            .find(|p| p.tenant == tenant(t))
            .expect("placed")
    }

    #[test]
    fn a_moved_tenant_is_placed_where_it_is_active_with_its_keys() {
        let link = "ab".repeat(32);
        let scans = [
            scan(
                "s0",
                vec![
                    holding(1, Residency::Departed, 1),
                    holding(2, Residency::Active, 1),
                ],
                vec![key(RoutingKeyKind::SiteSlug, "docs", 2)],
            ),
            scan(
                "s1",
                vec![holding(1, Residency::Active, 2)],
                vec![key(RoutingKeyKind::ShareLink, &link, 1)],
            ),
        ];
        // An older catalog: tenant 1 still on s0 at epoch 1.
        let older = Placement {
            tenant: tenant(1),
            org: OrgId::new("org-1"),
            short_id: format!("{:012x}", 1),
            shard: shard("s0"),
            epoch: PlacementEpoch(1),
            state: PlacementState::Active,
        };
        let plan = plan(&scans, &[older]);
        let moved = placed(&plan, 1);
        assert_eq!((moved.shard.as_str(), moved.epoch.0), ("s1", 2));
        assert_eq!(moved.state, PlacementState::Active);
        assert_eq!(placed(&plan, 2).shard.as_str(), "s0");
        assert_eq!(plan.routes.len(), 2);
        assert!(
            plan.conflicts.is_empty() && plan.issues.is_empty(),
            "{plan:?}"
        );
    }

    #[test]
    fn two_active_claims_keep_the_placement_at_an_epoch_no_shard_holds() {
        let scans = [
            scan(
                "s0",
                vec![holding(1, Residency::Active, 1)],
                vec![key(RoutingKeyKind::AccessKey, "RDKAAAAAAAAAAAAAAAAA", 1)],
            ),
            scan("s1", vec![holding(1, Residency::Active, 3)], vec![]),
        ];
        let existing = Placement {
            tenant: tenant(1),
            org: OrgId::new("org-1"),
            short_id: format!("{:012x}", 1),
            shard: shard("s1"),
            epoch: PlacementEpoch(3),
            state: PlacementState::Active,
        };
        let plan = plan(&scans, std::slice::from_ref(&existing));
        let kept = placed(&plan, 1);
        assert_eq!(kept.shard.as_str(), "s1", "unchanged, not guessed");
        assert_eq!(kept.epoch.0, 4, "above both claimants");
        assert_eq!(plan.conflicts.len(), 1);
        assert_eq!(plan.conflicts[0].shards, [shard("s0"), shard("s1")]);
        assert!(conflict_line(&plan.conflicts[0]).contains("s0, s1"));
        assert_eq!(plan.routes.len(), 1, "keys still lead to the tenant");

        // Rebuilding again does not raise the epoch further.
        let again = super::plan(&scans, &plan.placements);
        assert_eq!(placed(&again, 1).epoch.0, 4);
    }

    #[test]
    fn a_fenced_tenant_without_an_active_copy_is_moving_and_an_active_copy_wins() {
        let scans = [
            scan(
                "s0",
                vec![
                    holding(1, Residency::Fenced, 1),
                    holding(2, Residency::Fenced, 1),
                ],
                vec![],
            ),
            scan(
                "s1",
                vec![
                    holding(1, Residency::Importing, 2),
                    holding(2, Residency::Active, 2),
                ],
                vec![],
            ),
        ];
        let plan = plan(&scans, &[]);
        let moving = placed(&plan, 1);
        assert_eq!(
            (moving.shard.as_str(), moving.state),
            ("s0", PlacementState::Moving)
        );
        let cut_over = placed(&plan, 2);
        assert_eq!((cut_over.shard.as_str(), cut_over.epoch.0), ("s1", 2));
        assert_eq!(plan.conflicts, []);
    }

    #[test]
    fn an_organization_held_by_another_tenant_is_reported_not_written() {
        let mut other = holding(2, Residency::Active, 1);
        other.org = Some(OrgId::new("org-1"));
        let scans = [
            scan("s0", vec![holding(1, Residency::Active, 1)], vec![]),
            scan(
                "s1",
                vec![other],
                vec![key(RoutingKeyKind::SiteSlug, "docs", 2)],
            ),
        ];
        let plan = plan(&scans, &[]);
        assert!(plan.placements.is_empty(), "{plan:?}");
        assert!(plan.routes.is_empty(), "no route without a placement");
        assert_eq!(plan.issues.len(), 2, "{:?}", plan.issues);
    }

    #[test]
    fn a_key_two_tenants_hold_is_left_out_and_reconcile_names_every_difference() {
        let scans = [
            scan(
                "s0",
                vec![holding(1, Residency::Active, 1)],
                vec![key(RoutingKeyKind::SiteSlug, "docs", 1)],
            ),
            scan(
                "s1",
                vec![holding(2, Residency::Active, 1)],
                vec![
                    key(RoutingKeyKind::SiteSlug, "docs", 2),
                    key(RoutingKeyKind::SiteSlug, "blog", 2),
                ],
            ),
        ];
        let plan = plan(&scans, &[]);
        assert_eq!(plan.routes.len(), 1);
        assert!(plan.issues.iter().any(|i| i.contains("site_slug docs")));

        let stale = key(RoutingKeyKind::SiteSlug, "old", 1);
        let wrong = key(RoutingKeyKind::SiteSlug, "blog", 1);
        let mut catalog = vec![placed(&plan, 1).clone()];
        catalog[0].epoch = PlacementEpoch(7);
        let lines = differences(&plan, &catalog, &[stale, wrong], &[]);
        let text = lines.join("\n");
        assert!(text.contains("the catalog says s0 epoch 7"), "{text}");
        assert!(text.contains("no placement"), "{text}");
        assert!(
            text.contains("routing key site_slug blog: points at tenant"),
            "{text}"
        );
        assert!(
            text.contains("routing key site_slug old: no shard holds it"),
            "{text}"
        );
        let same = differences(&plan, &plan.placements, &plan.routes, &[]);
        assert_eq!(same, plan.issues, "only what the plan could not decide");
    }

    #[test]
    fn a_young_reservation_no_shard_holds_is_noted_not_a_difference() {
        let scans = [scan("s0", vec![holding(1, Residency::Active, 1)], vec![])];
        let plan = plan(&scans, &[]);
        let young = key(RoutingKeyKind::ShareLink, &"cd".repeat(32), 1);
        let old = key(RoutingKeyKind::SiteSlug, "old", 1);
        let catalog = [young.clone(), old];
        let lines = differences(
            &plan,
            &plan.placements,
            &catalog,
            std::slice::from_ref(&young),
        );
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("site_slug old"), "{lines:?}");
        let notes = pending_reservations(&plan, &[young]);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("not a difference"), "{notes:?}");
    }

    #[test]
    fn two_fenced_copies_are_a_conflict_left_on_the_placed_shard() {
        let scans = [
            scan("s0", vec![holding(1, Residency::Fenced, 2)], vec![]),
            scan("s1", vec![holding(1, Residency::Fenced, 3)], vec![]),
        ];
        let plan = plan(&scans, &[]);
        assert_eq!(plan.conflicts.len(), 1);
        let kept = placed(&plan, 1);
        assert_eq!((kept.shard.as_str(), kept.epoch.0), ("s0", 4));
    }

    #[test]
    fn unconfigured_shards_are_registered_live_ones_and_those_placing_tenants() {
        let mut retired = Shard::open(shard("s3"));
        retired.state = ShardState::Retired;
        let registered = [Shard::open(shard("s0")), Shard::open(shard("s1")), retired];
        let on_s2 = Placement {
            tenant: tenant(1),
            org: OrgId::new("org-1"),
            short_id: "1".into(),
            shard: shard("s2"),
            epoch: PlacementEpoch(1),
            state: PlacementState::Active,
        };
        let s0 = shard("s0");
        let configured = BTreeSet::from([&s0]);
        let missing = unconfigured(&registered, &[on_s2], &configured);
        assert_eq!(missing, BTreeSet::from([shard("s1"), shard("s2")]));
    }

    #[test]
    fn an_unheld_placement_is_reported_unless_it_is_provisioning() {
        let unheld = |state| Placement {
            tenant: tenant(9),
            org: OrgId::new("org-9"),
            short_id: "9".into(),
            shard: shard("s2"),
            epoch: PlacementEpoch(1),
            state,
        };
        let plan_active = plan(&[], &[unheld(PlacementState::Active)]);
        assert_eq!(plan_active.issues.len(), 1);
        let provisioning = plan(&[], &[unheld(PlacementState::Provisioning)]);
        assert_eq!(provisioning.issues, Vec::<String>::new());
    }
}
