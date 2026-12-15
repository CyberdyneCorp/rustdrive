//! Webhook subscriptions and deliveries (phase 5, decisions C8–C11).
//!
//! Pure rules only: the target URL's shape, the filter and its match, the delivery states, the
//! retry schedule and the deterministic `webhook-id`. Egress checks (HTTPS, private addresses,
//! the tenant allowlist) live behind the `EgressClient` port.

use std::fmt;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::Timestamp;
use crate::error::DomainError;
use crate::event::{EventKind, EventSeq, FeedVisibility};
use crate::ids::{DeliveryId, DriveId, NodeId, SubjectId, TenantId, WebhookId};
use crate::tenant::KekVersion;

/// Longest accepted `target_url`, in characters.
pub const MAX_TARGET_URL_LEN: usize = 2048;

/// Most entries in each list of a [`WebhookFilter`].
pub const MAX_FILTER_ENTRIES: usize = 50;

/// A subscription's target: an absolute `http(s)://` URL without user information or fragment.
/// No `\` anywhere (WHATWG parsers read it as `/`, which would move the host), and the
/// authority holds only ASCII letters, digits and `.-_:[]` (no percent-encoding; an
/// internationalized host is written in punycode), so [`TargetUrl::host`] is the host every
/// HTTP client connects to.
///
/// Only the shape is checked here. Whether the scheme must be HTTPS and whether the host may be
/// reached is the egress client's decision (`check_target`), which also knows the development
/// overrides.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TargetUrl {
    url: String,
    host_start: usize,
    host_end: usize,
}

impl TargetUrl {
    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let url = value.into();
        let invalid = |why: &'static str| DomainError::InvalidWebhook(why);
        if url.chars().count() > MAX_TARGET_URL_LEN {
            return Err(invalid("the target URL is longer than 2048 characters"));
        }
        if url.chars().any(|c| c.is_control() || c.is_whitespace()) || url.contains(['#', '\\']) {
            return Err(invalid(
                "the target URL may not hold spaces, control characters, backslashes or a fragment",
            ));
        }
        let rest =
            scheme_rest(&url).ok_or(invalid("the target URL must be http:// or https://"))?;
        let host_start = url.len() - rest.len();
        let authority_len = rest.find(['/', '?']).unwrap_or(rest.len());
        let authority = &rest[..authority_len];
        if authority.contains('@') {
            return Err(invalid("the target URL may not carry user information"));
        }
        if !authority.chars().all(is_authority_char) {
            return Err(invalid(
                "the target URL's host may hold only ASCII letters, digits and .-_:[]",
            ));
        }
        let host_len = host_len(authority);
        if host_len == 0 {
            return Err(invalid("the target URL has no host"));
        }
        Ok(Self {
            host_end: host_start + host_len,
            host_start,
            url,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.url
    }

    /// The host as written (an IPv6 literal keeps its brackets).
    pub fn host(&self) -> &str {
        &self.url[self.host_start..self.host_end]
    }

    pub fn is_https(&self) -> bool {
        self.url[..self.host_start].eq_ignore_ascii_case("https://")
    }
}

/// What follows `http://` or `https://` (case-insensitive), if the URL starts with either.
fn scheme_rest(url: &str) -> Option<&str> {
    ["https://", "http://"].into_iter().find_map(|scheme| {
        let head = url.get(..scheme.len())?;
        head.eq_ignore_ascii_case(scheme)
            .then(|| &url[scheme.len()..])
    })
}

fn is_authority_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']')
}

/// The length of the host in `authority`: up to the port, keeping an IPv6 literal whole.
fn host_len(authority: &str) -> usize {
    if authority.starts_with('[') {
        return authority.find(']').map_or(0, |end| end + 1);
    }
    authority.find(':').unwrap_or(authority.len())
}

impl fmt::Display for TargetUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.url)
    }
}

impl fmt::Debug for TargetUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TargetUrl({:?})", self.url)
    }
}

/// Which events a subscription receives. Every list is optional (empty matches everything) and
/// holds at most [`MAX_FILTER_ENTRIES`] entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebhookFilter {
    pub drives: Vec<DriveId>,
    /// Folder subtrees: an event matches when one of these is its node or an ancestor of it.
    pub folders: Vec<NodeId>,
    /// Only kinds webhooks deliver ([`deliverable`]).
    pub kinds: Vec<EventKind>,
    /// MIME types, exact or `type/*`.
    pub mime_types: Vec<String>,
}

/// What the dispatcher knows about one event when it matches filters.
#[derive(Debug, Clone, Copy)]
pub struct EventFacts<'a> {
    pub kind: EventKind,
    pub drive: Option<DriveId>,
    /// The event's node followed by its ancestors up to the drive root (empty without a node).
    pub lineage: &'a [NodeId],
    /// The event's `mime_type` field, else the node's current MIME type.
    pub mime_type: Option<&'a str>,
}

impl WebhookFilter {
    /// Refuses a list longer than [`MAX_FILTER_ENTRIES`] and kinds webhooks do not deliver
    /// (hidden and actor-only kinds never reach a webhook).
    pub fn validate(&self) -> Result<(), DomainError> {
        let lengths = [
            self.drives.len(),
            self.folders.len(),
            self.kinds.len(),
            self.mime_types.len(),
        ];
        if lengths.iter().any(|n| *n > MAX_FILTER_ENTRIES) {
            return Err(DomainError::InvalidWebhook(
                "each filter list holds at most 50 entries",
            ));
        }
        if let Some(kind) = self.kinds.iter().find(|k| !deliverable(**k)) {
            return Err(DomainError::UndeliverableKind(kind.as_str()));
        }
        Ok(())
    }

    /// Whether the event passes every non-empty list.
    pub fn matches(&self, event: &EventFacts<'_>) -> bool {
        let drive = self.drives.is_empty() || event.drive.is_some_and(|d| self.drives.contains(&d));
        let folder =
            self.folders.is_empty() || event.lineage.iter().any(|n| self.folders.contains(n));
        let kind = self.kinds.is_empty() || self.kinds.contains(&event.kind);
        let mime = self.mime_types.is_empty()
            || event
                .mime_type
                .is_some_and(|m| self.mime_types.iter().any(|p| mime_matches(p, m)));
        drive && folder && kind && mime
    }
}

/// Whether webhooks may deliver `kind`: the kinds the feed shows to readers, and the quota
/// levels (quotas Q14), whose delivery re-checks the owner's permission instead of a node.
pub fn deliverable(kind: EventKind) -> bool {
    matches!(
        kind.feed_visibility(),
        FeedVisibility::Readers | FeedVisibility::Quota
    )
}

/// Whether `mime` (parameters ignored) matches `pattern`: the same essence, or `type/*` of its
/// type. Case-insensitive.
pub fn mime_matches(pattern: &str, mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or_default().trim();
    let pattern = pattern.trim();
    match pattern.strip_suffix("/*") {
        Some(kind) => essence
            .split_once('/')
            .is_some_and(|(t, _)| t.eq_ignore_ascii_case(kind)),
        None => essence.eq_ignore_ascii_case(pattern),
    }
}

/// Whether a subscription receives deliveries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebhookStatus {
    Active,
    Disabled,
}

impl WebhookStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            WebhookStatus::Active => "active",
            WebhookStatus::Disabled => "disabled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [WebhookStatus::Active, WebhookStatus::Disabled]
            .into_iter()
            .find(|s| s.as_str() == value)
    }
}

/// Why a subscription was disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisabledReason {
    /// Its owner or a tenant admin disabled it (`PATCH {active: false}`).
    Owner,
    /// Every attempt failed for the failure window (C10).
    DeliveryFailures,
}

impl DisabledReason {
    pub fn as_str(self) -> &'static str {
        match self {
            DisabledReason::Owner => "owner",
            DisabledReason::DeliveryFailures => "delivery_failures",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [DisabledReason::Owner, DisabledReason::DeliveryFailures]
            .into_iter()
            .find(|r| r.as_str() == value)
    }
}

/// A webhook subscription. The signing secret is stored sealed under the tenant KEK with
/// associated data `(tenant, KEK version, subscription ID)` and is never read back to clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Webhook {
    pub id: WebhookId,
    pub tenant: TenantId,
    pub owner: SubjectId,
    pub target_url: TargetUrl,
    pub filter: WebhookFilter,
    pub sealed_secret: Vec<u8>,
    pub kek_version: KekVersion,
    pub status: WebhookStatus,
    pub disabled_reason: Option<DisabledReason>,
    /// The first failure of the current failure run; cleared by a success.
    pub failing_since: Option<Timestamp>,
    /// Only events after this receive deliveries: the safe watermark at creation.
    pub start_seq: EventSeq,
    /// The newest delivery generation: 0 for the dispatcher's, one more per replay (C11).
    pub generation: u32,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Where one delivery stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeliveryState {
    /// An attempt is queued (the first, or a retry).
    Pending,
    /// A 2xx answer was received.
    Delivered,
    /// The owner could not read the node or lost `drive.webhooks.manage`: nothing was sent.
    SkippedUnauthorized,
    /// The egress client refused the target: nothing was sent, and nothing is retried.
    BlockedEgress,
    /// The subscription was disabled or deleted before the delivery succeeded.
    Abandoned,
}

impl DeliveryState {
    pub const ALL: [DeliveryState; 5] = [
        DeliveryState::Pending,
        DeliveryState::Delivered,
        DeliveryState::SkippedUnauthorized,
        DeliveryState::BlockedEgress,
        DeliveryState::Abandoned,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DeliveryState::Pending => "pending",
            DeliveryState::Delivered => "delivered",
            DeliveryState::SkippedUnauthorized => "skipped_unauthorized",
            DeliveryState::BlockedEgress => "blocked_egress",
            DeliveryState::Abandoned => "abandoned",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }

    /// Whether no further attempt follows.
    pub fn is_final(self) -> bool {
        self != DeliveryState::Pending
    }
}

/// One event's delivery to one subscription in one generation (a replay is a new generation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookDelivery {
    pub id: DeliveryId,
    pub tenant: TenantId,
    pub subscription: WebhookId,
    pub event_seq: EventSeq,
    /// The event's kind and node, kept for the delivery log after the event is purged.
    pub event_kind: EventKind,
    pub node: Option<NodeId>,
    pub generation: u32,
    /// [`webhook_id`] of the subscription and event: the same for every attempt and replay.
    pub webhook_id: String,
    pub state: DeliveryState,
    pub attempts: u32,
    pub next_attempt_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

/// How one attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttemptStatus {
    Succeeded,
    /// A non-2xx answer, a timeout, a network error or an oversized answer.
    Failed,
    SkippedUnauthorized,
    BlockedEgress,
}

impl AttemptStatus {
    pub const ALL: [AttemptStatus; 4] = [
        AttemptStatus::Succeeded,
        AttemptStatus::Failed,
        AttemptStatus::SkippedUnauthorized,
        AttemptStatus::BlockedEgress,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            AttemptStatus::Succeeded => "succeeded",
            AttemptStatus::Failed => "failed",
            AttemptStatus::SkippedUnauthorized => "skipped_unauthorized",
            AttemptStatus::BlockedEgress => "blocked_egress",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }
}

/// One recorded attempt of a delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookAttempt {
    pub tenant: TenantId,
    pub delivery: DeliveryId,
    /// 1 for the first attempt.
    pub number: u32,
    pub at: Timestamp,
    pub status: AttemptStatus,
    pub response_code: Option<u16>,
    /// A class, never resolved addresses or response bodies: `timeout`, `network`,
    /// `too_large`, `http_status`, or an egress block class.
    pub error_class: Option<String>,
}

/// The waits before the 2nd to 6th attempts; every later attempt waits an hour.
const RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(30),
    Duration::from_mins(2),
    Duration::from_mins(10),
    Duration::from_mins(30),
    Duration::from_hours(1),
];

/// The wait after `failed` attempts have failed (`failed >= 1`) before the next one:
/// 30 s, 2 min, 10 min, 30 min, 1 h, then hourly.
pub fn retry_delay(failed: u32) -> Duration {
    let index = usize::try_from(failed.max(1) - 1).unwrap_or(usize::MAX);
    RETRY_DELAYS
        .get(index)
        .copied()
        .unwrap_or(RETRY_DELAYS[RETRY_DELAYS.len() - 1])
}

/// Whether a failed attempt at `now` disables the subscription: its failures started at
/// `failing_since`, `window` (24 h) or more ago.
pub fn failure_window_elapsed(failing_since: Timestamp, now: Timestamp, window: Duration) -> bool {
    let elapsed = now - failing_since;
    !elapsed.is_negative() && elapsed.unsigned_abs() >= window
}

/// The `webhook-id` of `seq`'s deliveries to `subscription`: `msg_` and the lower-case hex
/// SHA-256 of the subscription's 16 UUID bytes followed by the sequence number as 8 big-endian
/// bytes. The same for every attempt and every replay, so receivers deduplicate on it.
pub fn webhook_id(subscription: WebhookId, seq: EventSeq) -> String {
    let mut hash = Sha256::new();
    hash.update(subscription.as_uuid().as_bytes());
    hash.update(seq.0.to_be_bytes());
    format!("msg_{}", hex::encode(hash.finalize()))
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn target_urls_keep_their_host_and_refuse_bad_shapes() {
        let url = TargetUrl::parse("https://hooks.example.com:8443/rd?x=1").unwrap();
        assert_eq!(url.host(), "hooks.example.com");
        assert!(url.is_https());
        let url = TargetUrl::parse("HTTP://[::1]:80/").unwrap();
        assert_eq!(url.host(), "[::1]");
        assert!(!url.is_https());
        for bad in [
            "ftp://example.com/",
            "https://user:pw@example.com/",
            "https:///path",
            "https://example.com/a b",
            "https://example.com/#frag",
            "example.com",
            // Regression: `\` is a path separator to WHATWG parsers, so the request would go
            // to `evil.com` while `host()` named an allowed host.
            "https://evil.com\\.allowed.com/",
            "https://evil.com\\@allowed.com/",
            "https://allowed.com/a\\b",
            "https://evil%2ecom/",
            "https://exämple.com/",
        ] {
            assert!(TargetUrl::parse(bad).is_err(), "{bad}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_TARGET_URL_LEN));
        assert!(TargetUrl::parse(long).is_err());
    }

    fn id(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn filters_match_drive_subtree_kind_and_mime() {
        let drive = DriveId::from_uuid(Uuid::from_u128(9));
        let lineage = [id(3), id(2), id(1)];
        let event = EventFacts {
            kind: EventKind::FileCreated,
            drive: Some(drive),
            lineage: &lineage,
            mime_type: Some("image/png; charset=binary"),
        };
        assert!(WebhookFilter::default().matches(&event));
        let filter = WebhookFilter {
            drives: vec![drive],
            folders: vec![id(2)],
            kinds: vec![EventKind::FileCreated],
            mime_types: vec!["image/*".into()],
        };
        assert!(filter.matches(&event));
        let other_folder = WebhookFilter {
            folders: vec![id(7)],
            ..filter.clone()
        };
        assert!(!other_folder.matches(&event));
        let other_kind = WebhookFilter {
            kinds: vec![EventKind::FileRenamed],
            ..filter.clone()
        };
        assert!(!other_kind.matches(&event));
        let pdf = WebhookFilter {
            mime_types: vec!["application/pdf".into()],
            ..filter
        };
        assert!(!pdf.matches(&event));
        let no_mime = EventFacts {
            mime_type: None,
            ..event
        };
        assert!(!pdf.matches(&no_mime), "a MIME filter needs a MIME type");
    }

    #[test]
    fn filters_refuse_long_lists_and_undeliverable_kinds() {
        let ok = WebhookFilter {
            kinds: vec![EventKind::FileCreated, EventKind::HookCompleted],
            ..WebhookFilter::default()
        };
        assert!(ok.validate().is_ok());
        for kind in [EventKind::FileStarred, EventKind::WebhookCreated] {
            let filter = WebhookFilter {
                kinds: vec![kind],
                ..WebhookFilter::default()
            };
            assert!(filter.validate().is_err(), "{kind}");
        }
        let long = WebhookFilter {
            mime_types: vec!["text/plain".into(); MAX_FILTER_ENTRIES + 1],
            ..WebhookFilter::default()
        };
        assert!(long.validate().is_err());
    }

    #[test]
    fn quota_levels_are_deliverable_and_match_only_unfiltered_subscriptions() {
        for kind in [
            EventKind::QuotaWarning,
            EventKind::QuotaExceeded,
            EventKind::QuotaCleared,
        ] {
            assert!(deliverable(kind), "{kind}");
        }
        for kind in [EventKind::QuotaCapSet, EventKind::UsageCorrected] {
            assert!(!deliverable(kind), "{kind}");
        }
        let event = EventFacts {
            kind: EventKind::QuotaWarning,
            drive: None,
            lineage: &[],
            mime_type: None,
        };
        let kinds_only = WebhookFilter {
            kinds: vec![EventKind::QuotaWarning],
            ..WebhookFilter::default()
        };
        assert!(kinds_only.matches(&event));
        assert!(WebhookFilter::default().matches(&event));
        let folder = WebhookFilter {
            folders: vec![NodeId::from_uuid(uuid::Uuid::from_u128(1))],
            ..WebhookFilter::default()
        };
        let drive = WebhookFilter {
            drives: vec![DriveId::from_uuid(uuid::Uuid::from_u128(2))],
            ..WebhookFilter::default()
        };
        let mime = WebhookFilter {
            mime_types: vec!["text/*".into()],
            ..WebhookFilter::default()
        };
        for filtered in [folder, drive, mime] {
            assert!(!filtered.matches(&event), "{filtered:?}");
        }
    }

    #[test]
    fn the_retry_schedule_is_30s_2m_10m_30m_1h_then_hourly() {
        let minutes: Vec<u64> = (1..=8).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(
            minutes,
            [30, 120, 600, 1800, 3600, 3600, 3600, 3600],
            "seconds after each failed attempt"
        );
        assert_eq!(retry_delay(0), Duration::from_secs(30));
        assert_eq!(retry_delay(u32::MAX), Duration::from_secs(3600));
    }

    #[test]
    fn the_failure_window_ends_after_24_hours() {
        let start = Timestamp::UNIX_EPOCH;
        let day = Duration::from_hours(24);
        assert!(!failure_window_elapsed(start, start, day));
        let almost = start + time::Duration::hours(23);
        assert!(!failure_window_elapsed(start, almost, day));
        let after = start + time::Duration::hours(24);
        assert!(failure_window_elapsed(start, after, day));
        let before = start - time::Duration::hours(30);
        assert!(!failure_window_elapsed(start, before, day), "clock skew");
    }

    #[test]
    fn webhook_ids_are_deterministic_per_subscription_and_event() {
        let sub = WebhookId::from_uuid(Uuid::from_u128(1));
        let other = WebhookId::from_uuid(Uuid::from_u128(2));
        let id = webhook_id(sub, EventSeq(42));
        assert_eq!(id, webhook_id(sub, EventSeq(42)));
        assert_ne!(id, webhook_id(sub, EventSeq(43)));
        assert_ne!(id, webhook_id(other, EventSeq(42)));
        assert!(id.starts_with("msg_") && id.len() == 4 + 64);
        // SHA-256 of 15 zero bytes, 0x01, then 42 as 8 big-endian bytes.
        let mut input = [0u8; 24];
        input[15] = 1;
        input[23] = 42;
        let expected = format!("msg_{}", hex::encode(Sha256::digest(input)));
        assert_eq!(id, expected);
    }

    #[test]
    fn states_round_trip_and_only_pending_is_open() {
        for state in DeliveryState::ALL {
            assert_eq!(DeliveryState::parse(state.as_str()), Some(state));
            assert_eq!(state.is_final(), state != DeliveryState::Pending);
        }
        for status in AttemptStatus::ALL {
            assert_eq!(AttemptStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(
            WebhookStatus::parse("disabled"),
            Some(WebhookStatus::Disabled)
        );
        assert_eq!(
            DisabledReason::parse("delivery_failures"),
            Some(DisabledReason::DeliveryFailures)
        );
        assert_eq!(DisabledReason::parse("owner"), Some(DisabledReason::Owner));
    }
}
