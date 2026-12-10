-- Phase 9 (online tenant move, decision L4): events arriving by logical replication are
-- `moved_in`.
--
-- A fenced move copies events with `moved_in = true` (1102, 1104), so the destination's
-- dispatcher and audit enqueue skip them: the source already delivered and chained them. The
-- apply and table-sync workers of an online move write rows as the source holds them, with
-- `moved_in = false`, and run with `session_replication_role = replica`, so 1104's
-- `events_mark_imported` does not fire. This trigger fires only there: `ENABLE REPLICA` makes
-- it fire in replication workers (table sync and apply alike, proven by
-- `postgres/tests/logical_facts.rs`) and never in an API or worker session.
--
-- Duration: a function and a trigger. `CREATE TRIGGER` and `ALTER TABLE ... ENABLE REPLICA
-- TRIGGER` take a SHARE ROW EXCLUSIVE lock on `events`, which blocks its writes: a lock not
-- granted within 10 s fails the migration (run it again) instead of queueing every write.
SET LOCAL lock_timeout = '10s';

CREATE FUNCTION events_mark_moved_in() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    NEW.moved_in := true;
    RETURN NEW;
END
$$;

CREATE TRIGGER events_mark_moved_in BEFORE INSERT OR UPDATE ON events
    FOR EACH ROW EXECUTE FUNCTION events_mark_moved_in();
ALTER TABLE events ENABLE REPLICA TRIGGER events_mark_moved_in;
