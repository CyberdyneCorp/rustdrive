-- no-transaction
-- Version pruning (change `retention-legal-hold-worm`, decision R4): the files with more than
-- one version, which `versions.prune` walks for each tenant with a version rule. Most files have
-- one version and are not in it.
--
-- `CREATE INDEX CONCURRENTLY` cannot run inside a transaction, so this file is marked
-- `-- no-transaction` (its first line, read by sqlx) and holds this one statement only, like
-- 1100, 1291 and 1303.
--
-- Duration: two scans of `versions`, without blocking reads or writes; each phase first waits
-- for every older transaction to end. An interrupted build leaves an invalid index that
-- `IF NOT EXISTS` keeps: drop `versions_replaced` and run the migration again.
CREATE INDEX CONCURRENTLY IF NOT EXISTS versions_replaced ON versions (tenant_id, node_id)
    WHERE number > 1;
