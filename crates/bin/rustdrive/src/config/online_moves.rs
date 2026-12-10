//! Phase 9 (online tenant move, decisions L10, L12, L14–L16, L22): `move.online.*`, and the
//! transport rule of each shard's `replication_url`.
//!
//! The settings are read by the online move's steps (W2-ONLINE, W2-VERIFY, W2-LOGICAL); this
//! file only defines, bounds and documents them.
#![allow(
    dead_code,
    reason = "the settings are read by the phase-9 wave-2 streams"
)]

use serde::{Deserialize, Serialize};

use super::ConfigError;

/// Attempts to take the fence lock per fence (L16).
pub const FENCE_LOCK_ATTEMPTS: u32 = 3;

/// `move.online.*`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OnlineMoveConfig {
    /// The most WAL the subscription may trail the source by before the fence (L16).
    pub fence_max_lag_bytes: u64,
    /// The longest replication lag allowed before the fence.
    pub fence_max_lag_ms: u64,
    /// Consecutive samples, 1 s apart, within both lag limits before the fence.
    pub fence_stable_samples: u32,
    /// How long one attempt to take the fence lock waits for the tenant's transactions.
    pub fence_lock_timeout_ms: u64,
    /// The longest an online move keeps the tenant fenced; past it the move unfences and
    /// returns to `catching_up`.
    pub max_fence_seconds: u64,
    /// Fence attempts before the move aborts.
    pub max_fence_attempts: u32,
    /// Rows per chunk of verification pass 1 (L15).
    pub verify_chunk_rows: u32,
    /// How long `syncing` and `catching_up` may take before the move aborts (L7).
    pub max_sync_hours: u64,
    /// The share of the source's `max_slot_wal_keep_size` the move's slots may retain before
    /// the move aborts (L10). In (0, 1].
    pub max_retained_wal_fraction: f64,
    /// How long verification pass 3 may hold its snapshot on the destination (L15).
    pub post_verify_timeout_seconds: u64,
    /// Running online moves out of one source shard (L14).
    pub max_per_source_shard: u32,
    /// Running online moves into one destination shard (L14).
    pub max_per_destination_shard: u32,
    /// Lets a shard's `replication_url` use another `sslmode` than `verify-full` (kind and CI
    /// only, L12).
    pub allow_insecure_transport: bool,
}

impl Default for OnlineMoveConfig {
    fn default() -> Self {
        Self {
            fence_max_lag_bytes: 16 * 1024 * 1024,
            fence_max_lag_ms: 500,
            fence_stable_samples: 3,
            fence_lock_timeout_ms: 500,
            max_fence_seconds: 5,
            max_fence_attempts: 3,
            verify_chunk_rows: 10_000,
            max_sync_hours: 24,
            max_retained_wal_fraction: 0.5,
            post_verify_timeout_seconds: 3_600,
            max_per_source_shard: 1,
            max_per_destination_shard: 1,
            allow_insecure_transport: false,
        }
    }
}

impl OnlineMoveConfig {
    /// The integer bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 11] {
        [
            (
                "move.online.fence_max_lag_bytes",
                self.fence_max_lag_bytes,
                1,
                1 << 30,
            ),
            (
                "move.online.fence_max_lag_ms",
                self.fence_max_lag_ms,
                1,
                60_000,
            ),
            (
                "move.online.fence_stable_samples",
                self.fence_stable_samples.into(),
                1,
                60,
            ),
            (
                "move.online.fence_lock_timeout_ms",
                self.fence_lock_timeout_ms,
                10,
                10_000,
            ),
            (
                "move.online.max_fence_seconds",
                self.max_fence_seconds,
                1,
                300,
            ),
            (
                "move.online.max_fence_attempts",
                self.max_fence_attempts.into(),
                1,
                20,
            ),
            (
                "move.online.verify_chunk_rows",
                self.verify_chunk_rows.into(),
                100,
                1_000_000,
            ),
            (
                "move.online.max_sync_hours",
                self.max_sync_hours,
                1,
                24 * 30,
            ),
            (
                "move.online.post_verify_timeout_seconds",
                self.post_verify_timeout_seconds,
                60,
                86_400,
            ),
            (
                "move.online.max_per_source_shard",
                self.max_per_source_shard.into(),
                1,
                16,
            ),
            (
                "move.online.max_per_destination_shard",
                self.max_per_destination_shard.into(),
                1,
                16,
            ),
        ]
    }

    /// The bounds, the fence lock's attempts within the fence, and
    /// `max_retained_wal_fraction` in (0, 1].
    pub fn ensure_valid(&self) -> Result<(), ConfigError> {
        for (key, value, min, max) in self.limits() {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        if self.fence_lock_timeout_ms * u64::from(FENCE_LOCK_ATTEMPTS)
            > self.max_fence_seconds * 1000
        {
            return Err(ConfigError::Invalid(format!(
                "move.online.fence_lock_timeout_ms times its {FENCE_LOCK_ATTEMPTS} attempts must \
                 fit within move.online.max_fence_seconds"
            )));
        }
        let fraction = self.max_retained_wal_fraction;
        if !(fraction > 0.0 && fraction <= 1.0) {
            return Err(ConfigError::Invalid(
                "move.online.max_retained_wal_fraction must be greater than 0 and at most 1".into(),
            ));
        }
        Ok(())
    }
}

/// Every `sslmode` a PostgreSQL URL's query string sets, in order, keys and values
/// percent-decoded as libpq reads them (libpq keeps the last one).
pub fn sslmodes(url: &str) -> Vec<String> {
    let Some((_, query)) = url.split_once('?') else {
        return Vec::new();
    };
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(key, _)| percent_decode(key) == "sslmode")
        .map(|(_, value)| percent_decode(value))
        .collect()
}

/// Whether a replication connection string verifies the server's certificate and host name:
/// exactly one `sslmode`, `verify-full`. A repeated key is refused rather than resolved.
pub fn verifies_server(url: &str) -> bool {
    sslmodes(url) == ["verify-full"]
}

/// `%XX` escapes decoded; an invalid escape is kept as written (libpq refuses the URL).
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escaped {
            decoded.push(byte);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invalid(config: &OnlineMoveConfig) -> String {
        match config.ensure_valid() {
            Err(ConfigError::Invalid(message)) => message,
            other => panic!("expected an invalid setting, got {other:?}"),
        }
    }

    #[test]
    fn defaults_follow_the_design() {
        let c = OnlineMoveConfig::default();
        c.ensure_valid().unwrap();
        assert_eq!(c.fence_max_lag_bytes, 16 << 20);
        assert_eq!(
            (
                c.fence_max_lag_ms,
                c.fence_stable_samples,
                c.fence_lock_timeout_ms
            ),
            (500, 3, 500)
        );
        assert_eq!((c.max_fence_seconds, c.max_fence_attempts), (5, 3));
        assert_eq!((c.verify_chunk_rows, c.max_sync_hours), (10_000, 24));
        assert!((c.max_retained_wal_fraction - 0.5).abs() < f64::EPSILON);
        assert_eq!(c.post_verify_timeout_seconds, 3_600);
        assert_eq!(
            (c.max_per_source_shard, c.max_per_destination_shard),
            (1, 1)
        );
        assert!(!c.allow_insecure_transport);
    }

    #[test]
    fn fractions_outside_zero_to_one_are_refused() {
        for fraction in [0.0, -0.1, 1.01, f64::NAN, f64::INFINITY] {
            let c = OnlineMoveConfig {
                max_retained_wal_fraction: fraction,
                ..OnlineMoveConfig::default()
            };
            assert!(
                invalid(&c).contains("max_retained_wal_fraction"),
                "{fraction}"
            );
        }
        for fraction in [0.01, 1.0] {
            let c = OnlineMoveConfig {
                max_retained_wal_fraction: fraction,
                ..OnlineMoveConfig::default()
            };
            c.ensure_valid().unwrap();
        }
    }

    #[test]
    fn bounds_are_checked_and_the_lock_attempts_fit_the_fence() {
        let c = OnlineMoveConfig {
            max_fence_attempts: 0,
            ..OnlineMoveConfig::default()
        };
        assert!(invalid(&c).contains("move.online.max_fence_attempts"));
        let c = OnlineMoveConfig {
            fence_lock_timeout_ms: 2_000,
            max_fence_seconds: 5,
            ..OnlineMoveConfig::default()
        };
        assert!(invalid(&c).contains("fit within move.online.max_fence_seconds"));
    }

    #[test]
    fn only_verify_full_verifies_the_server() {
        assert!(verifies_server(
            "postgresql://rustdrive_replication@db0:5432/rd?sslmode=verify-full"
        ));
        assert!(verifies_server(
            "postgres://r@db0/rd?application_name=x&sslmode=verify-full&sslrootcert=/ca.pem"
        ));
        assert!(verifies_server(
            "postgres://r@db0/rd?ssl%6Dode=verify%2Dfull"
        ));
        assert_eq!(
            sslmodes("postgres://r@db0/rd?sslmode=a%zz&sslmode=%"),
            ["a%zz", "%"]
        );
        assert_eq!(sslmodes("postgres://r@db0/rd?sslmode=%+1"), ["%+1"]);
        for url in [
            "postgres://r@db0/rd",
            "postgres://r@db0/rd?sslmode=require",
            "postgres://r@db0/rd?sslmode=verify-ca",
            "postgres://r@db0/rd?sslmode=disable",
            "postgres://r@db0/rd?xsslmode=verify-full",
            // libpq takes the last value and decodes keys: neither hides a weaker mode.
            "postgres://r@db0/rd?sslmode=verify-full&sslmode=disable",
            "postgres://r@db0/rd?sslmode=verify-full&ssl%6Dode=require",
            "postgres://r@db0/rd?ssl%6dode=disable&sslmode=verify-full",
            "postgres://r@db0/rd?sslmode=verify-full&sslmode=verify-full",
            "host=db0 sslmode=verify-full",
        ] {
            assert!(!verifies_server(url), "{url}");
        }
    }
}
