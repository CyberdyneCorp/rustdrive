-- no-transaction
-- Phase 8 (tenant sharding, decision T9): the index the `audit_log` event key moves to (1104).
--
-- `audit_log.event_seq` was unique per database. A moved tenant's audit rows are copied
-- verbatim (the entry hash covers `eventSeq`, so renumbering would break every hash and
-- anchor after it), and its numbers may equal another tenant's on the destination shard. This
-- builds the unique index on `(tenant_id, event_seq)` without blocking readers or the audit
-- writer; 1104 swaps the unique constraint onto it.
--
-- `CREATE INDEX CONCURRENTLY` cannot run inside a transaction, so this file is marked
-- `-- no-transaction` (its first line, read by sqlx) and holds this one statement only.
--
-- Duration: two scans of `audit_log`, typically 5 to 15 seconds per 10 million entries,
-- without blocking reads or writes. Like 1100, each phase first waits for every transaction
-- older than the build, on any table. If it is interrupted it leaves an invalid index behind;
-- 1104 then rebuilds it, blocking reads and writes of `audit_log` for that build.
CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS audit_log_tenant_event_seq_key
    ON audit_log (tenant_id, event_seq);
