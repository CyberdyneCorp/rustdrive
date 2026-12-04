-- Change feed (tasks 9.3, 9.4; docs/api/changes.md).
--
-- Safe watermark. `events.seq` is drawn at insert, but transactions commit in another order, so
-- a reader that has seen seq 11 may still miss an uncommitted seq 10. Each event writer now
-- marks itself with a shared transaction-scoped advisory lock (namespace 0x52440003, the
-- `WRITER_NAMESPACE` of `crates/adapters/postgres/src/events_read.rs`) *before* it draws its
-- number, and holds it until it commits or rolls back. A reader takes the last number drawn,
-- then waits until every transaction holding that lock at that moment has ended: every number
-- up to the one it took is then committed or gone for good. Shared locks never conflict, so
-- writers never wait on each other or on readers; transactions that write no events never hold
-- the feed back.
CREATE FUNCTION events_next_seq() RETURNS bigint
LANGUAGE plpgsql VOLATILE AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(1380188163, 0);
    RETURN nextval('events_seq_seq');
END
$$;

ALTER TABLE events ALTER COLUMN seq SET DEFAULT events_next_seq();

-- `GET /v1/changes?driveId=` reads one drive's events in sequence order.
CREATE INDEX events_by_drive ON events (tenant_id, drive_id, seq) WHERE drive_id IS NOT NULL;
