//! The prerequisites probe of an online move (decisions L10, L12, L13): what the source and
//! the destination must provide, read without changing anything. Each check reports what it
//! found (a setting's value or a count, never a connection string). The probe also measures
//! the source's WAL rate for `planned`'s WAL estimate (L10).

use rustdrive_application::AppError;
use std::time::{Duration, Instant};

use rustdrive_application::ports::tenant_replicator::{
    Prerequisite, PrerequisiteCheck, ProbeReport, SourceWal,
};
use rustdrive_domain::shard::ShardId;
use sqlx::PgConnection;

use super::publication::published_tables;
use super::{PgTenantReplicator, step_err};

/// The role the subscriptions connect to a source as (L12).
const REPLICATION_ROLE: &str = "rustdrive_replication";

/// PostgreSQL 16: `pg_create_subscription`, `origin = none`, binary initial copy.
const MIN_VERSION: i32 = 160_000;

/// How long the probe watches the source's WAL position to measure its current rate.
const WAL_SAMPLE: Duration = Duration::from_secs(1);

/// The settings the probe reads on either shard.
#[derive(sqlx::FromRow)]
struct Server {
    version_num: i32,
    version: String,
}

/// What the source provides.
#[derive(sqlx::FromRow)]
struct Source {
    wal_level: String,
    free_slots: i32,
    free_senders: i32,
    /// `max_slot_wal_keep_size` in megabytes, `-1` when unbounded.
    keep_mb: i64,
    /// `None` when the role does not exist.
    role_ok: Option<bool>,
    role_attributes: Option<String>,
    /// Published tables the role may not read (all of them when it does not exist).
    ungranted: i64,
}

/// What the destination provides.
#[derive(sqlx::FromRow)]
struct Destination {
    free_workers: i32,
    sync_workers: i32,
    may_subscribe: bool,
    may_create: bool,
    may_read_origins: bool,
}

/// One prerequisite's finding on a shard: what was found and whether it suffices.
type Finding = (Prerequisite, String, bool);

/// Every check of [`Prerequisite::SOURCE`] on `from` and [`Prerequisite::DESTINATION`] on
/// `to`. 503 `shard_unavailable` when a shard cannot be reached.
pub async fn probe(
    r: &PgTenantReplicator,
    from: &ShardId,
    to: &ShardId,
) -> Result<ProbeReport, AppError> {
    if from == to {
        return Err(AppError::invalid("an online move needs two shards"));
    }
    let url = r
        .shard(from)?
        .replication_url
        .as_ref()
        .map(|u| u.0.as_str());
    let mut destination = r.conn(to).await?;
    let (to_server, dest) = destination_facts(&mut destination).await?;
    let mut source = r.conn(from).await?;
    let from_server = server(&mut source).await?;
    let src = source_facts(&mut source).await?;
    let source_wal = wal_rate(&mut source)
        .await?
        .map(|bytes_per_second| SourceWal {
            bytes_per_second,
            keep_bytes: u64::try_from(src.keep_mb)
                .ok()
                .map(|mb| mb.saturating_mul(1024 * 1024)),
        });
    let needed = 1 + dest.sync_workers;
    let mut source_findings = vec![version(&from_server)];
    source_findings.extend(source_checks(&src, needed));
    source_findings.extend(url_checks(url, r.settings.allow_insecure_transport));
    let destination_findings = [
        version(&to_server),
        (
            Prerequisite::ApplyWorkers,
            free(dest.free_workers, needed),
            dest.free_workers >= needed,
        ),
        (
            Prerequisite::CreateSubscription,
            privileges(&dest),
            dest.may_subscribe && dest.may_create && dest.may_read_origins,
        ),
    ];
    let checks = (source_findings.into_iter().map(|f| (from, f)))
        .chain(destination_findings.into_iter().map(|f| (to, f)))
        .map(|(shard, (item, found, ok))| PrerequisiteCheck {
            shard: shard.clone(),
            item,
            found,
            ok,
        })
        .collect();
    Ok(ProbeReport {
        from: from.clone(),
        to: to.clone(),
        checks,
        source_wal,
    })
}

/// The source's WAL rate in bytes per second: the larger of the rate over [`WAL_SAMPLE`] and
/// the average since the WAL statistics were reset, so neither a quiet second nor a long idle
/// history hides the other. `None` on a server in recovery (no WAL position of its own).
async fn wal_rate(conn: &mut PgConnection) -> Result<Option<u64>, AppError> {
    const POSITION: &str = "SELECT CASE WHEN pg_is_in_recovery() THEN NULL
                                 ELSE pg_wal_lsn_diff(pg_current_wal_lsn(), '0/0')::float8 END";
    let err = |e| step_err("measure the source's WAL rate", e);
    let first: Option<f64> = sqlx::query_scalar(POSITION)
        .fetch_one(&mut *conn)
        .await
        .map_err(err)?;
    let started = Instant::now();
    tokio::time::sleep(WAL_SAMPLE).await;
    let second: Option<f64> = sqlx::query_scalar(POSITION)
        .fetch_one(&mut *conn)
        .await
        .map_err(err)?;
    let average: Option<f64> = sqlx::query_scalar(
        "SELECT wal_bytes::float8 / extract(epoch FROM now() - stats_reset)::float8
         FROM pg_stat_wal WHERE now() - stats_reset > interval '1 second'",
    )
    .fetch_optional(&mut *conn)
    .await
    .map_err(err)?
    .flatten();
    let (Some(first), Some(second)) = (first, second) else {
        return Ok(None);
    };
    let sampled = (second - first) / started.elapsed().as_secs_f64();
    Ok(Some(bytes(sampled.max(average.unwrap_or(0.0)))))
}

/// A non-negative byte rate, rounded up.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a finite, non-negative rate far below u64::MAX"
)]
fn bytes(rate: f64) -> u64 {
    if rate.is_finite() && rate > 0.0 {
        rate.ceil() as u64
    } else {
        0
    }
}

fn version(server: &Server) -> Finding {
    (
        Prerequisite::ServerVersion,
        server.version.clone(),
        server.version_num >= MIN_VERSION,
    )
}

/// The source's settings, role and grants; `needed` slots and senders (the main one and one
/// per table-sync worker of the destination).
fn source_checks(src: &Source, needed: i32) -> [Finding; 6] {
    let role = src
        .role_attributes
        .clone()
        .unwrap_or_else(|| "missing".to_owned());
    let grants = format!(
        "{} of {} tables not readable",
        src.ungranted,
        published_tables().len()
    );
    [
        (
            Prerequisite::WalLevel,
            src.wal_level.clone(),
            src.wal_level == "logical",
        ),
        (
            Prerequisite::ReplicationSlots,
            free(src.free_slots, needed),
            src.free_slots >= needed,
        ),
        (
            Prerequisite::WalSenders,
            free(src.free_senders, needed),
            src.free_senders >= needed,
        ),
        (
            Prerequisite::WalRetention,
            keep(src.keep_mb),
            src.keep_mb > 0,
        ),
        (
            Prerequisite::ReplicationRole,
            role,
            src.role_ok == Some(true),
        ),
        (Prerequisite::ReplicationGrants, grants, src.ungranted == 0),
    ]
}

/// The source's `replication_url`: configured, and verifying the server unless allowed.
fn url_checks(url: Option<&str>, allow_insecure: bool) -> [Finding; 2] {
    let (found, ok) = transport(url, allow_insecure);
    [
        (Prerequisite::ReplicationUrl, configured(url), url.is_some()),
        (Prerequisite::Transport, found, ok),
    ]
}

fn free(free: i32, needed: i32) -> String {
    format!("{free} free, {needed} needed")
}

fn keep(mb: i64) -> String {
    match mb {
        -1 => "-1 (unbounded)".to_owned(),
        0 => "0 (keeps no WAL)".to_owned(),
        mb => format!("{mb}MB"),
    }
}

fn configured(url: Option<&str>) -> String {
    if url.is_some() {
        "configured"
    } else {
        "not configured"
    }
    .to_owned()
}

/// The `sslmode` the replication URL sets and whether it is acceptable (L12).
fn transport(url: Option<&str>, allow_insecure: bool) -> (String, bool) {
    let Some(url) = url else {
        return ("no replication_url".to_owned(), false);
    };
    let modes = sslmodes(url);
    let found = if modes.is_empty() {
        "no sslmode".to_owned()
    } else {
        format!("sslmode={}", modes.join(","))
    };
    if verifies_server(url) {
        return (found, true);
    }
    if allow_insecure {
        return (
            format!("{found} (move.online.allow_insecure_transport)"),
            true,
        );
    }
    (found, false)
}

fn privileges(dest: &Destination) -> String {
    let missing: Vec<&str> = [
        (dest.may_subscribe, "pg_create_subscription"),
        (dest.may_create, "CREATE on the database"),
        (
            dest.may_read_origins,
            "EXECUTE on pg_replication_origin_progress",
        ),
    ]
    .into_iter()
    .filter(|(ok, _)| !ok)
    .map(|(_, what)| what)
    .collect();
    if missing.is_empty() {
        "granted".to_owned()
    } else {
        format!("missing {}", missing.join(", "))
    }
}

async fn server(conn: &mut PgConnection) -> Result<Server, AppError> {
    sqlx::query_as(
        "SELECT current_setting('server_version_num')::int AS version_num,
                current_setting('server_version') AS version",
    )
    .fetch_one(conn)
    .await
    .map_err(|e| step_err("read the server version", e))
}

async fn source_facts(conn: &mut PgConnection) -> Result<Source, AppError> {
    let tables: Vec<&str> = published_tables().into_iter().map(|(t, _)| t).collect();
    sqlx::query_as(
        "WITH role AS (SELECT * FROM pg_roles WHERE rolname = $1)
         SELECT current_setting('wal_level') AS wal_level,
                current_setting('max_replication_slots')::int
                  - (SELECT count(*) FROM pg_replication_slots)::int AS free_slots,
                current_setting('max_wal_senders')::int
                  - (SELECT count(*) FROM pg_stat_replication)::int AS free_senders,
                (SELECT setting::bigint FROM pg_settings
                 WHERE name = 'max_slot_wal_keep_size') AS keep_mb,
                (SELECT rolcanlogin AND rolreplication AND NOT rolsuper FROM role) AS role_ok,
                (SELECT concat_ws(' ', CASE WHEN rolcanlogin THEN 'LOGIN' ELSE 'NOLOGIN' END,
                                  CASE WHEN rolreplication THEN 'REPLICATION'
                                       ELSE 'NOREPLICATION' END,
                                  CASE WHEN rolsuper THEN 'SUPERUSER' END)
                 FROM role) AS role_attributes,
                (SELECT count(*) FROM unnest($2::text[]) AS t (name)
                 WHERE NOT EXISTS (SELECT 1 FROM role)
                    OR to_regclass('public.' || quote_ident(t.name)) IS NULL
                    OR NOT has_table_privilege($1, to_regclass('public.' || quote_ident(t.name)),
                                               'SELECT')) AS ungranted",
    )
    .bind(REPLICATION_ROLE)
    .bind(&tables)
    .fetch_one(conn)
    .await
    .map_err(|e| step_err("read the source's settings", e))
}

async fn destination_facts(conn: &mut PgConnection) -> Result<(Server, Destination), AppError> {
    let server = server(&mut *conn).await?;
    let facts = sqlx::query_as(
        "SELECT current_setting('max_logical_replication_workers')::int
                  - (SELECT count(*) FROM pg_stat_subscription WHERE pid IS NOT NULL)::int
                  AS free_workers,
                current_setting('max_sync_workers_per_subscription')::int AS sync_workers,
                coalesce((SELECT rolsuper FROM pg_roles WHERE rolname = current_user), false)
                  OR coalesce(pg_has_role(current_user, to_regrole('pg_create_subscription'),
                                          'MEMBER'), false) AS may_subscribe,
                has_database_privilege(current_database(), 'CREATE') AS may_create,
                has_function_privilege('pg_replication_origin_progress(text, boolean)',
                                       'EXECUTE') AS may_read_origins",
    )
    .fetch_one(conn)
    .await
    .map_err(|e| step_err("read the destination's settings", e))?;
    Ok((server, facts))
}

/// Every `sslmode` a PostgreSQL URL's query string sets, in order, keys and values
/// percent-decoded as libpq reads them (libpq keeps the last one). The same rule as the
/// configuration's startup check (`config/online_moves.rs`).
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

/// Exactly one `sslmode`, `verify-full`: the connection verifies the server's certificate and
/// host name. A repeated key is refused rather than resolved.
pub fn verifies_server(url: &str) -> bool {
    sslmodes(url) == ["verify-full"]
}

/// `%XX` escapes decoded; an invalid escape is kept as written.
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

    #[test]
    fn only_one_verify_full_sslmode_verifies_the_server() {
        let url = |query: &str| format!("postgres://r:pw@h/db?{query}");
        assert!(verifies_server(&url("sslmode=verify-full")));
        assert!(verifies_server(&url(
            "connect_timeout=5&ssl%6Dode=verify%2Dfull"
        )));
        for insecure in [
            "sslmode=require",
            "sslmode=verify-full&sslmode=disable",
            "sslmode=verify-full&%73slmode=disable",
            "application_name=x",
        ] {
            assert!(!verifies_server(&url(insecure)), "{insecure}");
        }
        assert!(!verifies_server("postgres://r:pw@h/db"));
        assert_eq!(sslmodes(&url("sslmode=a&sslmode=b")), ["a", "b"]);
    }

    #[test]
    fn the_transport_check_names_the_mode_and_honours_the_test_flag() {
        let secure = "postgres://r@h/db?sslmode=verify-full";
        let plain = "postgres://r@h/db?sslmode=disable";
        assert_eq!(
            transport(Some(secure), false),
            ("sslmode=verify-full".into(), true)
        );
        assert_eq!(
            transport(Some(plain), false),
            ("sslmode=disable".into(), false)
        );
        let (found, ok) = transport(Some(plain), true);
        assert!(ok && found.contains("allow_insecure_transport"), "{found}");
        assert_eq!(transport(None, true), ("no replication_url".into(), false));
        assert_eq!(transport(Some("postgres://r@h/db"), false).0, "no sslmode");
    }

    #[test]
    fn wal_rates_are_whole_non_negative_bytes() {
        assert_eq!(bytes(1.2), 2);
        assert_eq!(bytes(0.0), 0);
        assert_eq!(bytes(-3.0), 0);
        assert_eq!(bytes(f64::NAN), 0);
        assert_eq!(bytes(f64::INFINITY), 0);
    }

    #[test]
    fn the_findings_say_what_is_missing() {
        assert_eq!(keep(-1), "-1 (unbounded)");
        assert_eq!(keep(0), "0 (keeps no WAL)");
        assert_eq!(keep(1024), "1024MB");
        assert_eq!(free(3, 5), "3 free, 5 needed");
        let dest = Destination {
            free_workers: 4,
            sync_workers: 2,
            may_subscribe: false,
            may_create: true,
            may_read_origins: false,
        };
        assert_eq!(
            privileges(&dest),
            "missing pg_create_subscription, EXECUTE on pg_replication_origin_progress"
        );
    }
}
