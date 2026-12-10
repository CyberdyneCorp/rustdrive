//! The move's publication on the source (decisions L2, L3, L5): generated from the manifest,
//! read back from the catalog and compared before any subscription exists.
//!
//! Published: every table the manifest copies verbatim (`copy`, `copy_events`, `copy_audit`,
//! `copy_identity`) with the tenant's row filter (`tenants` on `id`), and `move_markers` for the
//! final-position marker (L8). Not published: the drained and renumbered `relationship_outbox`
//! and `audit_pending`, the shard-local `skip` table and every `none` table. `publish` leaves
//! out `truncate`, which row filters do not apply to.

use std::collections::BTreeMap;

use rustdrive_application::AppError;
use rustdrive_domain::TenantId;
use sqlx::PgConnection;

use super::super::manifest::{MANIFEST, Rule};
use super::{exec, ident, step_err};

/// The marker table of L8: published, never copied by the manifest.
pub const MARKERS: &str = "move_markers";

/// The operations a move's publication publishes: never `truncate`.
const OPERATIONS: [&str; 3] = ["insert", "update", "delete"];

/// The tables a move publishes and the column naming the tenant in each, in manifest order,
/// `move_markers` last.
pub fn published_tables() -> Vec<(&'static str, &'static str)> {
    let copied = MANIFEST.iter().filter(|e| {
        matches!(
            e.rule,
            Rule::Copy | Rule::CopyEvents | Rule::CopyAudit | Rule::CopyIdentity
        )
    });
    copied
        .map(|e| (e.table, e.key()))
        .chain([(MARKERS, "tenant_id")])
        .collect()
}

/// A publication as the catalog describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    pub all_tables: bool,
    /// Schemas published whole (`FOR TABLES IN SCHEMA`).
    pub schemas: Vec<String>,
    /// The operations published, among `insert`, `update`, `delete` and `truncate`.
    pub operations: Vec<String>,
    /// Each published table's row filter as PostgreSQL prints it, `None` without one; tables
    /// with a column list are recorded with the filter `column list`.
    pub tables: BTreeMap<String, Option<String>>,
}

/// The row filter of a table keyed by `key`, as PostgreSQL prints it back.
fn filter(key: &str, tenant: TenantId) -> String {
    format!("({key} = '{}'::uuid)", tenant.as_uuid())
}

/// What the publication of `tenant`'s move must be.
pub fn expected(tenant: TenantId) -> Definition {
    Definition {
        all_tables: false,
        schemas: Vec::new(),
        operations: OPERATIONS.map(str::to_owned).to_vec(),
        tables: published_tables()
            .into_iter()
            .map(|(table, key)| (table.to_owned(), Some(filter(key, tenant))))
            .collect(),
    }
}

/// `CREATE PUBLICATION` for `tenant`'s move: every published table with its row filter. The
/// tenant ID is a UUID and the names come from the manifest, so nothing else is interpolated.
fn create_sql(name: &str, tenant: TenantId) -> String {
    let tables = published_tables()
        .into_iter()
        .map(|(table, key)| {
            format!(
                "ONLY public.{} WHERE ({} = '{}')",
                ident(table),
                ident(key),
                tenant.as_uuid()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "CREATE PUBLICATION {} FOR TABLE {tables} WITH (publish = '{}')",
        ident(name),
        OPERATIONS.join(", ")
    )
}

/// Creates the publication unless it exists (a resumed `preparing`).
pub async fn create(conn: &mut PgConnection, name: &str, tenant: TenantId) -> Result<(), AppError> {
    if read(conn, name).await?.is_none() {
        exec(conn, "create the publication", &create_sql(name, tenant)).await?;
    }
    Ok(())
}

/// The publication's flags (`pg_publication`).
#[derive(sqlx::FromRow)]
struct Flags {
    oid: sqlx::postgres::types::Oid,
    puballtables: bool,
    operations: Vec<String>,
}

/// The publication `name` as the catalog holds it; `None` when it does not exist.
pub async fn read(conn: &mut PgConnection, name: &str) -> Result<Option<Definition>, AppError> {
    let flags: Option<Flags> = sqlx::query_as(
        "SELECT oid, puballtables,
                array_remove(ARRAY[CASE WHEN pubinsert THEN 'insert' END,
                                   CASE WHEN pubupdate THEN 'update' END,
                                   CASE WHEN pubdelete THEN 'delete' END,
                                   CASE WHEN pubtruncate THEN 'truncate' END], NULL) AS operations
         FROM pg_publication WHERE pubname = $1",
    )
    .bind(name)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| step_err("read the publication", e))?;
    let Some(flags) = flags else {
        return Ok(None);
    };
    let schemas: Vec<String> = sqlx::query_scalar(
        "SELECT pnnspid::regnamespace::text FROM pg_publication_namespace
         WHERE pnpubid = $1 ORDER BY 1",
    )
    .bind(flags.oid)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| step_err("read the publication's schemas", e))?;
    let rows: Vec<(String, Option<String>, bool)> = sqlx::query_as(
        "SELECT CASE WHEN c.relnamespace = 'public'::regnamespace THEN c.relname::text
                     ELSE c.oid::regclass::text END,
                pg_get_expr(pr.prqual, pr.prrelid), pr.prattrs IS NOT NULL
         FROM pg_publication_rel pr JOIN pg_class c ON c.oid = pr.prrelid
         WHERE pr.prpubid = $1",
    )
    .bind(flags.oid)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| step_err("read the publication's tables", e))?;
    let tables = rows
        .into_iter()
        .map(|(table, filter, columns)| {
            let filter = if columns {
                Some("column list".to_owned())
            } else {
                filter
            };
            (table, filter)
        })
        .collect();
    Ok(Some(Definition {
        all_tables: flags.puballtables,
        schemas,
        operations: flags.operations,
        tables,
    }))
}

/// How `found` differs from `expected`, one line per difference; empty when they agree.
pub fn differences(expected: &Definition, found: &Definition) -> Vec<String> {
    let mut problems = Vec::new();
    if found.all_tables {
        problems.push("it publishes all tables".to_owned());
    }
    if !found.schemas.is_empty() {
        problems.push(format!("it publishes schemas {}", found.schemas.join(", ")));
    }
    for operation in ["insert", "update", "delete", "truncate"] {
        let want = expected.operations.iter().any(|o| o == operation);
        let got = found.operations.iter().any(|o| o == operation);
        if want != got {
            let does = if got { "publishes" } else { "does not publish" };
            problems.push(format!("it {does} {operation}"));
        }
    }
    for (table, want) in &expected.tables {
        match found.tables.get(table) {
            None => problems.push(format!("table {table} is missing")),
            Some(got) if got != want => problems.push(format!(
                "table {table} has the filter {}",
                got.as_deref().unwrap_or("none")
            )),
            Some(_) => {}
        }
    }
    for table in found.tables.keys() {
        if !expected.tables.contains_key(table) {
            problems.push(format!("table {table} is not in the manifest"));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn tenant() -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(7))
    }

    #[test]
    fn the_published_tables_follow_the_manifest() {
        let tables = published_tables();
        assert_eq!(tables.len(), 57, "56 copied tables and the markers");
        assert_eq!(tables.first(), Some(&("tenants", "id")));
        assert_eq!(tables.last(), Some(&(MARKERS, "tenant_id")));
        for unpublished in [
            "relationship_outbox",
            "audit_pending",
            "blob_orphan_sightings",
            "tenant_residency",
            "move_replication",
            "move_applied_keys",
        ] {
            assert!(
                !tables.iter().any(|(t, _)| *t == unpublished),
                "{unpublished}"
            );
        }
    }

    #[test]
    fn the_statement_filters_every_table_and_never_publishes_truncate() {
        let sql = create_sql("rd_move_0", tenant());
        let uuid = tenant().as_uuid().to_string();
        assert!(sql.starts_with(
            "CREATE PUBLICATION \"rd_move_0\" FOR TABLE ONLY public.\"tenants\" WHERE (\"id\" = '"
        ));
        assert_eq!(sql.matches(&uuid).count(), 57);
        assert!(sql.ends_with("WITH (publish = 'insert, update, delete')"));
        assert!(!sql.to_lowercase().contains("truncate"));
    }

    #[test]
    fn the_read_back_names_every_difference() {
        let want = expected(tenant());
        assert_eq!(differences(&want, &want), Vec::<String>::new());

        let mut found = want.clone();
        found.tables.remove("nodes");
        found.tables.insert("relationship_outbox".into(), None);
        found
            .tables
            .insert("events".into(), Some("(tenant_id IS NOT NULL)".into()));
        found
            .tables
            .insert("labels".into(), Some("column list".into()));
        found.operations.push("truncate".into());
        found.all_tables = true;
        found.schemas = vec!["public".into()];
        let problems = differences(&want, &found);
        for expected in [
            "it publishes all tables",
            "it publishes schemas public",
            "it publishes truncate",
            "table nodes is missing",
            "table relationship_outbox is not in the manifest",
            "table events has the filter (tenant_id IS NOT NULL)",
            "table labels has the filter column list",
        ] {
            assert!(
                problems.iter().any(|p| p == expected),
                "{expected}: {problems:?}"
            );
        }
        assert_eq!(problems.len(), 7, "{problems:?}");

        let other = expected(TenantId::from_uuid(Uuid::from_u128(8)));
        assert_eq!(
            differences(&want, &other).len(),
            57,
            "another tenant's filter"
        );
        let mut quiet = want.clone();
        quiet.operations.retain(|o| o != "delete");
        assert_eq!(differences(&want, &quiet), ["it does not publish delete"]);
    }
}
