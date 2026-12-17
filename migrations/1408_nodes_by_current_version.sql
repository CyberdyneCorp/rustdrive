-- no-transaction
-- Deleting versions (change `retention-legal-hold-worm`): the index behind the foreign key
-- `nodes_current_version_fk`. Deleting a version makes PostgreSQL look for a node that names it as
-- its current one; without an index that reads every node of the tenant for each deleted version,
-- so deleting 500 files of a tenant with 100,000 nodes took about 4 s. `versions.prune` and the
-- trash purge delete versions all the time. Folders have no version and are not in it.
--
-- `CREATE INDEX CONCURRENTLY` cannot run inside a transaction, so this file is marked
-- `-- no-transaction` (its first line, read by sqlx) and holds this one statement only, like
-- 1100, 1291, 1303 and 1407.
--
-- Duration: two scans of `nodes`, without blocking reads or writes; each phase first waits for
-- every older transaction to end. An interrupted build leaves an invalid index that
-- `IF NOT EXISTS` keeps: drop `nodes_by_current_version` and run the migration again.
CREATE INDEX CONCURRENTLY IF NOT EXISTS nodes_by_current_version
    ON nodes (tenant_id, current_version_id) WHERE current_version_id IS NOT NULL;
