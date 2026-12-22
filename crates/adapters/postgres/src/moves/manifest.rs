//! The table manifest (decision T17): every table of a shard database with the rule a tenant
//! move applies to it, in foreign-key order (parents first). The copy follows this order; the
//! departed purge runs it backwards.
//!
//! [`check`] compares the manifest with the database: a table without a rule, a rule naming a
//! missing table, a tenant table without its key column, or a foreign key whose parent is
//! copied after its child is a problem, and so is a copied column drawing from a sequence the
//! move does not advance (`sequences::ADVANCED`). `tests/move_manifest.rs` runs it on a freshly
//! migrated shard, so a migration that adds a table must add its rule here.

use std::collections::BTreeSet;

use rustdrive_application::AppError;
use sqlx::PgPool;

use super::shard_err;

/// What a move does with a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// The tenant's rows are copied verbatim.
    Copy,
    /// `events`: copied verbatim with their sequence numbers; the destination's import trigger
    /// (migration 1104) marks them `moved_in`, so the checksum leaves that column out.
    CopyEvents,
    /// `audit_log`, `audit_checkpoints`: copied through the destination's audit role, entries
    /// in chain order, so `audit_check_link` re-checks every link as it arrives.
    CopyAudit,
    /// `credit_ledger`: copied with its identity values, then the identity is advanced.
    CopyIdentity,
    /// `relationship_outbox`: copied without its identity column `id`, in `id` order, so the
    /// destination numbers the rows anew in the same commit order. Its pending entries move
    /// with the tenant: without a graph (`authz.backend = "postgres"`) nothing delivers them
    /// and a later switch to Pyloros does, from the shard the tenant is on then. With a graph
    /// the drain step waits until the relay delivered them first.
    CopyRenumbered,
    /// Must be empty for the tenant before the copy (the move's drain step) and is not
    /// copied: `audit_pending`.
    Drain,
    /// Shard-local evidence that does not move with the tenant (`blob_orphan_sightings`).
    Skip,
    /// Not a tenant's table: installation, shard or migration state.
    None,
}

/// How the departed purge deletes a table's rows of the tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purge {
    /// Batches of rows by the tenant key.
    Rows,
    /// Through `rustdrive_purge_departed_audit` (migration 1122).
    Audit,
    /// `nodes`: leaves first, every node but the drive roots (the parent key is
    /// self-referencing and a root is referenced by its drive).
    Tree,
    /// `drives`: each with its root node, in one statement (they reference each other).
    WithRoots,
    /// Deleted by the cascade of a parent the purge deletes later (`versions` with their
    /// node, `comments` with theirs, `site_snapshots` with their site): their own references
    /// (a node's current version, a site's current snapshot, a reply's parent) would refuse a
    /// batch of their rows alone.
    Cascade,
    /// Never purged (rule [`Rule::None`]).
    Never,
}

/// One table of the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub table: &'static str,
    pub rule: Rule,
    pub purge: Purge,
    /// Copied in the same destination transaction, right after this table: the tables a
    /// deferred foreign key ties to it in a cycle (a drive and its root node, a node and its
    /// current version, a site and its current snapshot), which only hold together at commit,
    /// and the checkpoints of the audit log, which only the purge function can clear with it.
    pub with: &'static [&'static str],
}

impl Entry {
    /// The column naming the tenant: `id` in `tenants`, `tenant_id` everywhere else.
    pub fn key(&self) -> &'static str {
        if self.table == "tenants" {
            "id"
        } else {
            "tenant_id"
        }
    }

    /// The table is copied by a move.
    pub fn copied(&self) -> bool {
        matches!(
            self.rule,
            Rule::Copy
                | Rule::CopyEvents
                | Rule::CopyAudit
                | Rule::CopyIdentity
                | Rule::CopyRenumbered
        )
    }

    /// The identity column the destination draws anew (rule [`Rule::CopyRenumbered`]): left
    /// out of the copy and the checksum, and the order the rows are copied in.
    pub fn renumbered(&self) -> Option<&'static str> {
        (self.rule == Rule::CopyRenumbered).then_some("id")
    }

    /// Rows go through the destination's audit role.
    pub fn audited(&self) -> bool {
        self.rule == Rule::CopyAudit
    }

    /// The order the source streams rows in: chain order for the audit log, so each entry
    /// arrives after the one it links to; identity order for a renumbered table, so the
    /// destination's numbers keep it.
    pub fn order_by(&self) -> Option<&'static str> {
        if self.table == "audit_log" {
            return Some("seq");
        }
        self.renumbered()
    }

    /// Columns the checksum leaves out: the destination sets them on import.
    pub fn checksum_skips(&self) -> &'static [&'static str] {
        match self.rule {
            Rule::CopyEvents => &["moved_in"],
            Rule::CopyRenumbered => &["id"],
            _ => &[],
        }
    }
}

const fn entry(table: &'static str, rule: Rule, purge: Purge) -> Entry {
    Entry {
        table,
        rule,
        purge,
        with: &[],
    }
}

const fn copy(table: &'static str) -> Entry {
    entry(table, Rule::Copy, Purge::Rows)
}

/// Every shard table, parents first.
pub const MANIFEST: &[Entry] = &[
    copy("tenants"),
    copy("tenant_keks"),
    copy("key_rotations"),
    copy("tenant_users"),
    copy("tenant_credits"),
    entry("credit_ledger", Rule::CopyIdentity, Purge::Rows),
    copy("tenant_egress"),
    // Quotas and usage metering (Q18): the plan cache, the counters and caps, the snapshots.
    copy("tenant_quotas"),
    copy("tenant_usage"),
    copy("user_usage"),
    copy("usage_snapshots"),
    copy("groups"),
    copy("group_members"),
    copy("blobs"),
    // Thumbnails (TH15): a row per source blob, naming the picture's blob; objects stay in the
    // shared bucket.
    copy("thumbnails"),
    // AI insights (AI20): the consent, a row per source blob naming the document's blob, and the
    // daily counts, so nothing is sent again after a move.
    copy("tenant_ai"),
    copy("ai_insights"),
    copy("ai_usage"),
    Entry {
        with: &["nodes", "versions"],
        ..entry("drives", Rule::Copy, Purge::WithRoots)
    },
    entry("nodes", Rule::Copy, Purge::Tree),
    entry("versions", Rule::Copy, Purge::Cascade),
    // Retention and legal hold (R19): the policies (their folders are nodes), the holds with
    // their targets, and the row that counts them.
    copy("retention_policies"),
    copy("legal_holds"),
    copy("legal_hold_targets"),
    copy("tenant_retention"),
    copy("drive_members"),
    copy("node_stars"),
    copy("permissions"),
    copy("share_index"),
    copy("share_links"),
    copy("file_requests"),
    copy("file_request_uploads"),
    copy("metadata_schemas"),
    copy("metadata"),
    copy("labels"),
    copy("node_labels"),
    copy("annotations"),
    entry("comments", Rule::Copy, Purge::Cascade),
    copy("comment_mentions"),
    copy("access_keys"),
    copy("bucket_aliases"),
    copy("dav_locks"),
    copy("s3_multipart_uploads"),
    copy("s3_multipart_parts"),
    copy("s3_multipart_orphans"),
    copy("uploads"),
    copy("jobs"),
    copy("idempotency_keys"),
    entry("events", Rule::CopyEvents, Purge::Rows),
    copy("webhook_subscriptions"),
    copy("webhook_deliveries"),
    copy("webhook_attempts"),
    copy("hook_components"),
    copy("hook_bindings"),
    copy("hook_runs"),
    copy("ipfs_pins"),
    copy("ipfs_remote_pinning"),
    copy("arweave_archives"),
    copy("confirmation_tokens"),
    Entry {
        with: &["site_snapshots"],
        ..copy("sites")
    },
    entry("site_snapshots", Rule::Copy, Purge::Cascade),
    copy("site_snapshot_files"),
    copy("rebac_backfill_progress"),
    Entry {
        with: &["audit_checkpoints"],
        ..entry("audit_log", Rule::CopyAudit, Purge::Audit)
    },
    entry("audit_checkpoints", Rule::CopyAudit, Purge::Audit),
    copy("audit_anchoring"),
    copy("audit_anchors"),
    copy("audit_verify_progress"),
    entry("audit_pending", Rule::Drain, Purge::Audit),
    entry("relationship_outbox", Rule::CopyRenumbered, Purge::Rows),
    entry("blob_orphan_sightings", Rule::Skip, Purge::Rows),
    entry("tenant_residency", Rule::None, Purge::Never),
    entry("webhook_dispatch_state", Rule::None, Purge::Never),
    entry("schema_meta", Rule::None, Purge::Never),
    // Phase 9: a shard's own record of its online moves (1200, 1202), and the final-position
    // markers (1205), which a move publishes but never copies or verifies; the teardown
    // deletes a move's rows of all three.
    entry("move_replication", Rule::None, Purge::Never),
    entry("move_applied_keys", Rule::None, Purge::Never),
    entry("move_markers", Rule::None, Purge::Never),
    entry("_sqlx_migrations", Rule::None, Purge::Never),
];

/// The manifest entry of `table`.
pub fn entry_of(table: &str) -> Option<&'static Entry> {
    MANIFEST.iter().find(|e| e.table == table)
}

/// The copied tables, in copy order (the [`TenantMover::tables`] list).
///
/// [`TenantMover::tables`]: rustdrive_application::ports::tenant_mover::TenantMover::tables
pub fn copied_tables() -> Vec<String> {
    MANIFEST
        .iter()
        .filter(|e| e.copied())
        .map(|e| e.table.to_owned())
        .collect()
}

/// The entry whose copy also writes `table` (a member of its `with` list).
pub fn copied_with(table: &str) -> Option<&'static Entry> {
    MANIFEST.iter().find(|e| e.with.contains(&table))
}

/// A foreign key between two tables of the schema.
#[derive(Debug, sqlx::FromRow)]
struct ForeignKey {
    child: String,
    parent: String,
    deferrable: bool,
}

/// What is wrong between the manifest and the database `pool` reaches; empty when they agree.
pub async fn check(pool: &PgPool) -> Result<Vec<String>, AppError> {
    let tables: Vec<(String, bool)> = sqlx::query_as(
        "SELECT c.relname::text,
                EXISTS (SELECT 1 FROM pg_attribute a
                        WHERE a.attrelid = c.oid AND a.attname = 'tenant_id'
                          AND NOT a.attisdropped)
         FROM pg_class c
         WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p')
           AND NOT c.relispartition",
    )
    .fetch_all(pool)
    .await
    .map_err(shard_err)?;
    let keys: Vec<ForeignKey> = sqlx::query_as(
        "SELECT conrelid::regclass::text AS child, confrelid::regclass::text AS parent,
                condeferrable AS deferrable
         FROM pg_constraint
         WHERE contype = 'f' AND connamespace = 'public'::regnamespace",
    )
    .fetch_all(pool)
    .await
    .map_err(shard_err)?;
    let drawn: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.relname::text, a.attname::text
         FROM pg_class c
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
         WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p')
           AND pg_get_serial_sequence(c.oid::regclass::text, a.attname) IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .map_err(shard_err)?;
    let mut problems = table_problems(&tables);
    problems.extend(keys.iter().filter_map(order_problem));
    problems.extend(drawn.iter().filter_map(|(t, c)| sequence_problem(t, c)));
    Ok(problems)
}

/// A copied column drawing from a sequence the move does not advance: the moved tenant's next
/// number on the destination could repeat one it brought along. A renumbered column is not
/// copied: the destination draws it.
fn sequence_problem(table: &str, column: &str) -> Option<String> {
    let copied = entry_of(table).is_some_and(|e| e.copied() && e.renumbered() != Some(column));
    let advanced = super::sequences::ADVANCED.contains(&(table, column));
    (copied && !advanced)
        .then(|| format!("column {table}.{column} draws from a sequence the move does not advance"))
}

/// Tables without a rule, rules without a table, tenant tables without the key column.
fn table_problems(tables: &[(String, bool)]) -> Vec<String> {
    let present: BTreeSet<&str> = tables.iter().map(|(t, _)| t.as_str()).collect();
    let mut problems: Vec<String> = tables
        .iter()
        .filter(|(t, _)| entry_of(t).is_none())
        .map(|(t, _)| format!("table {t} has no rule in the move manifest"))
        .collect();
    for e in MANIFEST.iter().filter(|e| !present.contains(e.table)) {
        problems.push(format!(
            "the move manifest names a missing table {}",
            e.table
        ));
    }
    for (table, has_tenant) in tables {
        let Some(e) = entry_of(table) else { continue };
        let keyed = e.key() == "id" || *has_tenant;
        if e.rule != Rule::None && !keyed {
            problems.push(format!("table {table} has a tenant rule but no tenant_id"));
        }
    }
    problems
}

/// The table whose copy writes `table`: its group's leader, or itself.
fn group_leader(table: &str) -> &str {
    copied_with(table).map_or(table, |leader| leader.table)
}

/// A foreign key the copy order breaks: its parent must come first, unless it is the same
/// table or a deferred key inside one copy group.
fn order_problem(key: &ForeignKey) -> Option<String> {
    let position = |t: &str| MANIFEST.iter().position(|e| e.table == t);
    let (child, parent) = (position(&key.child)?, position(&key.parent)?);
    let same_group = group_leader(&key.child) == group_leader(&key.parent);
    if parent <= child || (key.deferrable && same_group) {
        return None;
    }
    Some(format!(
        "table {} references {}, which the move manifest copies later",
        key.child, key.parent
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_groups_follow_their_leader() {
        let names: BTreeSet<&str> = MANIFEST.iter().map(|e| e.table).collect();
        assert_eq!(names.len(), MANIFEST.len());
        for leader in MANIFEST.iter().filter(|e| !e.with.is_empty()) {
            let at = MANIFEST.iter().position(|e| e == leader).unwrap_or(0);
            for (offset, member) in leader.with.iter().enumerate() {
                assert_eq!(MANIFEST[at + 1 + offset].table, *member);
                assert!(entry_of(member).is_some_and(Entry::copied));
            }
        }
    }

    #[test]
    fn tenants_come_first_and_only_tenant_rows_are_copied() {
        let copied = copied_tables();
        assert_eq!(copied.first().map(String::as_str), Some("tenants"));
        for skipped in ["audit_pending", "tenant_residency", "blob_orphan_sightings"] {
            assert!(!copied.iter().any(|t| t == skipped), "{skipped}");
        }
        assert_eq!(entry_of("tenants").map(Entry::key), Some("id"));
        assert_eq!(entry_of("nodes").map(Entry::key), Some("tenant_id"));
    }

    #[test]
    fn a_table_without_a_rule_and_a_misordered_key_are_reported() {
        let tables = vec![("tenants".to_owned(), false), ("scratch".to_owned(), true)];
        let problems = table_problems(&tables);
        assert!(problems.iter().any(|p| p.contains("scratch has no rule")));
        let backwards = ForeignKey {
            child: "tenants".into(),
            parent: "nodes".into(),
            deferrable: false,
        };
        assert!(order_problem(&backwards).is_some());
        let cycle = ForeignKey {
            child: "nodes".into(),
            parent: "versions".into(),
            deferrable: true,
        };
        assert_eq!(order_problem(&cycle), None, "a deferred key inside a group");
    }

    #[test]
    fn only_advanced_sequences_of_copied_tables_pass() {
        assert_eq!(sequence_problem("events", "seq"), None);
        assert_eq!(
            sequence_problem("relationship_outbox", "id"),
            None,
            "renumbered on the destination"
        );
        assert_eq!(sequence_problem("audit_pending", "id"), None, "not copied");
        assert!(sequence_problem("labels", "rank").is_some());
    }

    /// Without a graph nothing delivers the outbox, so its entries move with the tenant: in
    /// commit order, numbered anew by the destination, the identity left out of the checksum.
    #[test]
    fn the_outbox_is_copied_in_commit_order_and_renumbered() {
        let outbox = entry_of("relationship_outbox").unwrap();
        assert!(outbox.copied());
        assert_eq!(outbox.renumbered(), Some("id"));
        assert_eq!(outbox.order_by(), Some("id"));
        assert_eq!(outbox.checksum_skips(), ["id"]);
        let nodes = entry_of("nodes").unwrap();
        assert_eq!((nodes.renumbered(), nodes.order_by()), (None, None));
        assert_eq!(entry_of("audit_log").unwrap().order_by(), Some("seq"));
    }
}
