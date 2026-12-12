//! Tenant sharding (phase 8, decisions T2–T8): shard identities, tenant placements, shard
//! residency and the routing keys of tenant-less entry points.
//!
//! Every tenant lives on exactly one PostgreSQL shard. The catalog records where
//! ([`Placement`]); each shard records what it owns ([`Residency`]), and only the shard's own
//! record decides whether a transaction may run there.

use std::fmt;
use std::str::FromStr;

use crate::ids::{OrgId, TenantId};

/// A shard's name: `^[a-z][a-z0-9]{0,15}$`.
///
/// The grammar has no upper-case letters and no `_`, so a shard ID survives being upper-cased
/// into an environment variable (`RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE`, where `__`
/// separates sections) and lower-cased back by the configuration loader.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShardId(String);

/// A shard name that breaks [`ShardId`]'s grammar.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid shard ID: 1 to 16 characters of a-z and 0-9, starting with a letter")]
pub struct InvalidShardId;

impl ShardId {
    pub const MAX_CHARS: usize = 16;

    /// The shard of a single-database installation.
    pub fn single() -> Self {
        Self("s0".to_owned())
    }

    pub fn parse(value: &str) -> Result<Self, InvalidShardId> {
        let mut bytes = value.bytes();
        let starts_with_letter = bytes.next().is_some_and(|b| b.is_ascii_lowercase());
        let rest_allowed = bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if starts_with_letter && rest_allowed && value.len() <= Self::MAX_CHARS {
            Ok(Self(value.to_owned()))
        } else {
            Err(InvalidShardId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The ID as an environment-variable segment (`s1` → `S1`).
    pub fn env_segment(&self) -> String {
        self.0.to_ascii_uppercase()
    }

    /// The ID an environment-variable segment names (`S1` → `s1`).
    pub fn from_env_segment(segment: &str) -> Result<Self, InvalidShardId> {
        Self::parse(&segment.to_ascii_lowercase())
    }
}

impl FromStr for ShardId {
    type Err = InvalidShardId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for ShardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ShardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ShardId({:?})", self.0)
    }
}

/// Text enums stored in the catalog and the shards: `as_str` for writing, `parse` for reading.
macro_rules! text_enum {
    ($(#[$doc:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

text_enum!(
    /// A shard's lifecycle in the catalog.
    ShardState {
        Active => "active",
        Draining => "draining",
        Retired => "retired",
    }
);

text_enum!(
    /// A placement's lifecycle: created by the first request, active once the shard holds the
    /// tenant, moving while a move is fenced (T8, T16).
    PlacementState {
        Provisioning => "provisioning",
        Active => "active",
        Moving => "moving",
    }
);

text_enum!(
    /// What a shard's own `tenant_residency` row says about a tenant (T5): only `active` runs
    /// writes, `fenced` runs reads only, anything else refuses the transaction.
    Residency {
        Importing => "importing",
        Active => "active",
        Fenced => "fenced",
        Departed => "departed",
    }
);

text_enum!(
    /// The tenant-less keys the catalog resolves to a tenant (T7).
    RoutingKeyKind {
        ShareLink => "share_link",
        FileRequest => "file_request",
        AccessKey => "access_key",
        SiteSlug => "site_slug",
    }
);

impl RoutingKeyKind {
    /// Longest key the catalog stores.
    pub const MAX_KEY_CHARS: usize = 256;

    /// Whether `key` has this kind's shape: token hashes are 64 lower-case hex digits (the
    /// SHA-256 the shard stores), other keys 1 to 256 characters.
    pub fn accepts(self, key: &str) -> bool {
        match self {
            Self::ShareLink | Self::FileRequest => {
                key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            }
            Self::AccessKey | Self::SiteSlug => {
                !key.is_empty() && key.chars().count() <= Self::MAX_KEY_CHARS
            }
        }
    }
}

/// A routing key and the tenant it resolves to (T7), as the catalog and the shards record it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteKey {
    pub kind: RoutingKeyKind,
    pub key: String,
    pub tenant: TenantId,
}

text_enum!(
    /// How a tenant move gets the rows across, as the catalog records it (`tenant_moves.mode`):
    /// `fenced` copies under the fence (phase 8, T16), `online` streams them with logical
    /// replication before a short fence (phase 9, L1, L7).
    MoveMode {
        Fenced => "fenced",
        Online => "online",
    }
);

text_enum!(
    /// The mode an operator asks for (`rustdrive admin tenant move --mode`, L13): `auto` runs
    /// online when the prerequisites probe passes, else fenced when the fenced estimate fits
    /// `move.max_fenced_seconds`, else refuses. Resolved to a [`MoveMode`] at `planned`.
    MoveModeRequest {
        Auto => "auto",
        Online => "online",
        Fenced => "fenced",
    }
);

text_enum!(
    /// How an online move verifies under the fence (L15, `tenant_moves.verify_mode`):
    /// `incremental` compares counts and the rows applied since pass 1 (pass 3 checks
    /// everything after cut-over), `full` runs the phase-8 checksum of every table. A fenced
    /// move always verifies in full.
    VerifyMode {
        Incremental => "incremental",
        Full => "full",
    }
);

/// The steps of a tenant move, in order (T16, L7). `Done` and `Aborted` are final. Steps of
/// one mode only are refused for the other by the catalog (migration 1240): see
/// [`MoveMode::steps`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MoveStep {
    Planned,
    Preparing,
    /// Online: the subscription copies the tenant's tables until each is ready.
    Syncing,
    /// Online: verification pass 1 and the lag threshold.
    CatchingUp,
    /// Online: job claims paused until no job of the tenant runs.
    Quiescing,
    Fencing,
    Draining,
    /// Fenced: the copy of every manifest table.
    Copying,
    /// Online: the marker applied, the subscription disabled.
    FinalSync,
    Verifying,
    CuttingOver,
    /// Online: verification pass 3 and the source side's teardown.
    PostVerifying,
    CleanupPending,
    Done,
    Aborted,
}

impl MoveStep {
    pub const ALL: [MoveStep; 15] = [
        Self::Planned,
        Self::Preparing,
        Self::Syncing,
        Self::CatchingUp,
        Self::Quiescing,
        Self::Fencing,
        Self::Draining,
        Self::Copying,
        Self::FinalSync,
        Self::Verifying,
        Self::CuttingOver,
        Self::PostVerifying,
        Self::CleanupPending,
        Self::Done,
        Self::Aborted,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Preparing => "preparing",
            Self::Syncing => "syncing",
            Self::CatchingUp => "catching_up",
            Self::Quiescing => "quiescing",
            Self::Fencing => "fencing",
            Self::Draining => "draining",
            Self::Copying => "copying",
            Self::FinalSync => "final_sync",
            Self::Verifying => "verifying",
            Self::CuttingOver => "cutting_over",
            Self::PostVerifying => "post_verifying",
            Self::CleanupPending => "cleanup_pending",
            Self::Done => "done",
            Self::Aborted => "aborted",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }

    /// `Done` or `Aborted`.
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Done | Self::Aborted)
    }

    /// Before `CuttingOver`: the move can still abort and leave the tenant on its source.
    pub fn can_abort(self) -> bool {
        self < Self::CuttingOver
    }

    /// Whether a move of `mode` passes through this step (`Aborted` belongs to both).
    pub fn belongs_to(self, mode: MoveMode) -> bool {
        self == Self::Aborted || mode.steps().contains(&self)
    }

    /// The steps a move of `mode` passes through when it does not abort, in order: what the
    /// operator API answers as `steps` and the CLI renders, so no client hard-codes the phase
    /// lists. `Aborted` is a terminal state outside both sequences.
    pub fn sequence(mode: MoveMode) -> &'static [MoveStep] {
        mode.steps()
    }

    /// This step's position in `mode`'s [`sequence`](Self::sequence); `None` for `Aborted`
    /// and for a step of the other mode.
    pub fn index_in(self, mode: MoveMode) -> Option<usize> {
        Self::sequence(mode).iter().position(|s| *s == self)
    }
}

impl fmt::Display for MoveStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl MoveMode {
    /// The steps a move of this mode passes through when it does not abort, in order.
    pub fn steps(self) -> &'static [MoveStep] {
        use MoveStep as S;
        match self {
            Self::Fenced => &[
                S::Planned,
                S::Preparing,
                S::Fencing,
                S::Draining,
                S::Copying,
                S::Verifying,
                S::CuttingOver,
                S::CleanupPending,
                S::Done,
            ],
            Self::Online => &[
                S::Planned,
                S::Preparing,
                S::Syncing,
                S::CatchingUp,
                S::Quiescing,
                S::Fencing,
                S::Draining,
                S::FinalSync,
                S::Verifying,
                S::CuttingOver,
                S::PostVerifying,
                S::CleanupPending,
                S::Done,
            ],
        }
    }
}

/// Bumped by every move of a tenant, so tokens and caches of an earlier placement are told
/// apart (T10). Every tenant starts at [`PlacementEpoch::FIRST`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlacementEpoch(pub i64);

impl PlacementEpoch {
    pub const FIRST: Self = Self(1);

    #[must_use]
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// A registered shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shard {
    pub id: ShardId,
    pub state: ShardState,
    /// Whether the placement policy may put new tenants here.
    pub accepts_tenants: bool,
    /// Relative capacity, at least 1: `least_tenants` compares `tenants / weight`.
    pub weight: u32,
}

impl Shard {
    /// An active shard that accepts tenants, with weight 1.
    pub fn open(id: ShardId) -> Self {
        Self {
            id,
            state: ShardState::Active,
            accepts_tenants: true,
            weight: 1,
        }
    }
}

/// Where a tenant lives, as the catalog records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub tenant: TenantId,
    pub org: OrgId,
    /// The tenant's object-key prefix (`t/{short_id}/`), unique across shards.
    pub short_id: String,
    pub shard: ShardId,
    pub epoch: PlacementEpoch,
    pub state: PlacementState,
}

/// How the catalog picks a shard for a new organization (T8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementPolicy {
    /// Among active shards accepting tenants, the lowest `tenants / weight`, ties by ID.
    LeastTenants,
    /// This shard, which must be active (operator pre-placement; it may be closed to the
    /// policy).
    Shard(ShardId),
}

/// The `least_tenants` choice: among active shards that accept tenants, the lowest
/// `tenants / weight`, ties broken by the lower ID. `tenants` gives each shard's placements.
pub fn least_tenants<'a>(
    shards: impl IntoIterator<Item = (&'a Shard, u64)>,
) -> Option<&'a ShardId> {
    shards
        .into_iter()
        .filter(|(shard, _)| shard.state == ShardState::Active && shard.accepts_tenants)
        .min_by(|(a, a_tenants), (b, b_tenants)| {
            // a_tenants / a.weight against b_tenants / b.weight, without division.
            let left = u128::from(*a_tenants) * u128::from(b.weight.max(1));
            let right = u128::from(*b_tenants) * u128::from(a.weight.max(1));
            left.cmp(&right).then_with(|| a.id.cmp(&b.id))
        })
        .map(|(shard, _)| &shard.id)
}

/// The object-key prefix of a new tenant: the last 12 hex digits of its ID. For `UUIDv7` IDs
/// these are random bits, so the prefix reveals neither the organization nor the creation time.
pub fn short_id_for(tenant: TenantId) -> String {
    let hex = tenant.as_uuid().simple().to_string();
    hex[hex.len() - 12..].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use uuid::Uuid;

    #[test]
    fn shard_ids_follow_the_grammar() {
        for valid in ["s", "s0", "s1", "eu1", "a234567890abcdef"] {
            assert_eq!(ShardId::parse(valid).unwrap().as_str(), valid);
        }
        for invalid in [
            "",
            "0s",
            "S1",
            "s_1",
            "s-1",
            "s 1",
            "a234567890abcdefg",
            "é",
        ] {
            assert_eq!(ShardId::parse(invalid), Err(InvalidShardId), "{invalid:?}");
        }
    }

    #[test]
    fn the_single_database_shard_is_s0() {
        assert_eq!(ShardId::single().as_str(), "s0");
    }

    proptest! {
        /// Every valid ID maps to an environment segment and back to itself, and the segment
        /// holds no `_`, so it never merges with the `__` section separator.
        #[test]
        fn shard_ids_round_trip_through_environment_names(id in "[a-z][a-z0-9]{0,15}") {
            let shard = ShardId::parse(&id).unwrap();
            let segment = shard.env_segment();
            prop_assert!(!segment.contains('_'));
            prop_assert_eq!(segment.to_ascii_uppercase(), segment.clone());
            let name = format!("RUSTDRIVE_DATABASE__SHARDS__{segment}__URL_FILE");
            let back = name.split("__").nth(2).unwrap();
            prop_assert_eq!(ShardId::from_env_segment(back).unwrap(), shard);
        }

        #[test]
        fn strings_outside_the_grammar_are_refused(id in "\\PC{0,20}") {
            let valid = id.len() <= 16
                && id.starts_with(|c: char| c.is_ascii_lowercase())
                && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
            prop_assert_eq!(ShardId::parse(&id).is_ok(), valid);
        }
    }

    #[test]
    fn text_enums_round_trip() {
        for state in ShardState::ALL {
            assert_eq!(ShardState::parse(state.as_str()), Some(*state));
        }
        for state in PlacementState::ALL {
            assert_eq!(PlacementState::parse(state.as_str()), Some(*state));
        }
        for residency in Residency::ALL {
            assert_eq!(Residency::parse(residency.as_str()), Some(*residency));
        }
        for kind in RoutingKeyKind::ALL {
            assert_eq!(RoutingKeyKind::parse(kind.as_str()), Some(*kind));
        }
        assert_eq!(Residency::parse("gone"), None);
    }

    #[test]
    fn move_modes_and_steps_round_trip() {
        for mode in MoveMode::ALL {
            assert_eq!(MoveMode::parse(mode.as_str()), Some(*mode));
        }
        for request in MoveModeRequest::ALL {
            assert_eq!(MoveModeRequest::parse(request.as_str()), Some(*request));
        }
        for verify in VerifyMode::ALL {
            assert_eq!(VerifyMode::parse(verify.as_str()), Some(*verify));
        }
        for step in MoveStep::ALL {
            assert_eq!(MoveStep::parse(step.as_str()), Some(step));
        }
        assert_eq!(MoveStep::parse("gone"), None);
        assert_eq!(MoveModeRequest::parse("auto"), Some(MoveModeRequest::Auto));
        assert_eq!(MoveMode::parse("auto"), None, "auto is resolved first");
    }

    /// Each mode walks its steps in the order the step enum (and so `can_abort` and the
    /// abort's `>= Fencing` checks) assumes, ending at `Done`.
    #[test]
    fn each_mode_walks_its_steps_in_order() {
        for mode in MoveMode::ALL {
            let steps = mode.steps();
            assert!(steps.windows(2).all(|w| w[0] < w[1]), "{mode}");
            assert_eq!(steps.last(), Some(&MoveStep::Done));
            assert!(!steps.contains(&MoveStep::Aborted));
        }
        for step in MoveStep::ALL {
            let modes = MoveMode::ALL
                .iter()
                .filter(|m| step.belongs_to(**m))
                .count();
            assert!(modes >= 1, "{step} belongs to no mode");
        }
        assert!(MoveStep::Copying.belongs_to(MoveMode::Fenced));
        assert!(!MoveStep::Copying.belongs_to(MoveMode::Online));
        for online in ["syncing", "catching_up", "quiescing", "final_sync"] {
            let step = MoveStep::parse(online).unwrap();
            assert!(step.belongs_to(MoveMode::Online) && !step.belongs_to(MoveMode::Fenced));
            assert!(step.can_abort() && !step.is_finished(), "{online}");
        }
        assert!(!MoveStep::PostVerifying.can_abort());
        assert!(MoveStep::Aborted.belongs_to(MoveMode::Online));
    }

    #[test]
    fn each_mode_has_its_step_sequence() {
        let names = |mode| -> Vec<&str> {
            MoveStep::sequence(mode)
                .iter()
                .map(|s| s.as_str())
                .collect()
        };
        assert_eq!(
            names(MoveMode::Fenced),
            [
                "planned",
                "preparing",
                "fencing",
                "draining",
                "copying",
                "verifying",
                "cutting_over",
                "cleanup_pending",
                "done"
            ]
        );
        assert_eq!(
            names(MoveMode::Online),
            [
                "planned",
                "preparing",
                "syncing",
                "catching_up",
                "quiescing",
                "fencing",
                "draining",
                "final_sync",
                "verifying",
                "cutting_over",
                "post_verifying",
                "cleanup_pending",
                "done"
            ]
        );
        assert_eq!(MoveStep::CatchingUp.index_in(MoveMode::Online), Some(3));
        assert_eq!(MoveStep::Copying.index_in(MoveMode::Fenced), Some(4));
        assert_eq!(MoveStep::Copying.index_in(MoveMode::Online), None);
        assert_eq!(MoveStep::Aborted.index_in(MoveMode::Fenced), None);
    }

    #[test]
    fn routing_keys_have_their_kind_shape() {
        let hash = "ab".repeat(32);
        assert!(RoutingKeyKind::ShareLink.accepts(&hash));
        assert!(RoutingKeyKind::FileRequest.accepts(&hash));
        assert!(!RoutingKeyKind::ShareLink.accepts(&hash.to_uppercase()));
        assert!(!RoutingKeyKind::ShareLink.accepts(&hash[2..]));
        assert!(RoutingKeyKind::SiteSlug.accepts("docs"));
        assert!(RoutingKeyKind::AccessKey.accepts("RDAKEXAMPLE"));
        assert!(!RoutingKeyKind::SiteSlug.accepts(""));
        assert!(!RoutingKeyKind::AccessKey.accepts(&"k".repeat(257)));
    }

    #[test]
    fn epochs_start_at_one_and_count_up() {
        assert_eq!(PlacementEpoch::FIRST.next(), PlacementEpoch(2));
    }

    fn shard(id: &str, weight: u32) -> Shard {
        Shard {
            weight,
            ..Shard::open(ShardId::parse(id).unwrap())
        }
    }

    #[test]
    fn least_tenants_weighs_counts_and_breaks_ties_by_id() {
        let (s0, s1) = (shard("s0", 1), shard("s1", 2));
        // 10 / 1 against 10 / 2: the heavier shard wins.
        assert_eq!(least_tenants([(&s0, 10), (&s1, 10)]), Some(&s1.id));
        // 5 / 1 against 10 / 2: a tie, the lower ID wins.
        assert_eq!(least_tenants([(&s1, 10), (&s0, 5)]), Some(&s0.id));
    }

    #[test]
    fn least_tenants_skips_closed_and_inactive_shards() {
        let closed = Shard {
            accepts_tenants: false,
            ..shard("s0", 1)
        };
        let draining = Shard {
            state: ShardState::Draining,
            ..shard("s1", 1)
        };
        let open = shard("s2", 1);
        assert_eq!(
            least_tenants([(&closed, 0), (&draining, 0), (&open, 50)]),
            Some(&open.id)
        );
        assert_eq!(least_tenants([(&closed, 0)]), None);
    }

    #[test]
    fn short_ids_are_the_random_tail_of_the_tenant_id() {
        let id = TenantId::from_uuid(Uuid::from_u128(0x0011_2233_4455_6677_8899_aabb_ccdd_eeff));
        assert_eq!(short_id_for(id), "aabbccddeeff");
    }
}
