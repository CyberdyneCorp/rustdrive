-- Phase 8 (tenant sharding, decision T9): `events` is keyed by `(tenant_id, seq)`, and events
-- a tenant move imported are marked.
--
-- `moved_in`: a move copies the tenant's events from another shard with their sequence
-- numbers. The source shard dispatched them to webhooks and chained them into its audit log
-- before the move drained it, so the webhook dispatcher and the audit enqueue trigger (1104)
-- skip them; the change feed returns them like any other event.
--
-- The primary key moves onto the unique index 1101 built concurrently. Nothing references
-- `events` by foreign key. The sequence and the safe watermark (0250) are unchanged: each
-- shard keeps its own.
--
-- Duration: milliseconds. The new column has a constant default, stored in the catalog
-- (PostgreSQL 11+), so no row is rewritten. `ADD COLUMN` takes an ACCESS EXCLUSIVE lock on
-- `events`, held until this migration commits, so reads and writes of `events` (the change
-- feed, SSE, the webhook dispatcher) wait for the whole file. Only when a concurrent build of
-- 1100 or 1101 was interrupted (its index is missing or invalid) is that index built here
-- instead, which then blocks every read and write of `events` for the build (see 1101 for
-- its duration).
--
-- `lock_timeout`: if a long transaction holds `events`, the lock request would queue behind
-- it and every later reader and writer behind the request. After 10 s the migration fails
-- instead (nothing applied, `rustdrive migrate` can be retried), as the fenced move does.
SET LOCAL lock_timeout = '10s';

ALTER TABLE events ADD COLUMN moved_in boolean NOT NULL DEFAULT false;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_index
        WHERE indexrelid = to_regclass('events_by_seq') AND indisvalid AND indisready
    ) THEN
        DROP INDEX IF EXISTS events_by_seq;
        CREATE INDEX events_by_seq ON events (seq);
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_index
        WHERE indexrelid = to_regclass('events_tenant_seq') AND indisvalid AND indisready
    ) THEN
        DROP INDEX IF EXISTS events_tenant_seq;
        CREATE UNIQUE INDEX events_tenant_seq ON events (tenant_id, seq);
    END IF;
END
$$;

-- `USING INDEX` renames the index to `events_pkey`.
ALTER TABLE events
    DROP CONSTRAINT events_pkey,
    ADD CONSTRAINT events_pkey PRIMARY KEY USING INDEX events_tenant_seq;

-- The primary key now serves a tenant's events in sequence order.
DROP INDEX events_by_tenant;
