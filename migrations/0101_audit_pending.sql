-- Queue of audited events the audit writer has not chained yet (decision A3, docs/audit.md).
--
-- The writer used to find pending events with an anti-join over every audited event, which
-- grew with the whole history. A trigger now records each audited event here when it is
-- inserted. The row commits or rolls back with the event, so the writer sees exactly the
-- committed, unchained events, in any commit order, and deletes their rows in the same
-- transaction that appends the chain entries. A tick therefore costs O(pending).
CREATE TABLE audit_pending (
    event_seq bigint PRIMARY KEY
);

-- Runs with the migration owner's rights, so the API role needs no grant on the queue.
CREATE FUNCTION audit_enqueue() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp AS $$
BEGIN
    INSERT INTO audit_pending (event_seq) VALUES (NEW.seq);
    RETURN NULL;
END
$$;

CREATE TRIGGER events_audit_enqueue AFTER INSERT ON events
    FOR EACH ROW WHEN (NEW.audited) EXECUTE FUNCTION audit_enqueue();

-- Events written before this migration that are not chained yet.
INSERT INTO audit_pending (event_seq)
SELECT e.seq FROM events e
WHERE e.audited AND NOT EXISTS (SELECT 1 FROM audit_log a WHERE a.event_seq = e.seq);

-- 0100's default privileges granted the API role everything on new tables: take it back.
REVOKE ALL ON audit_pending FROM PUBLIC, rustdrive_api;
GRANT SELECT, DELETE ON audit_pending TO rustdrive_audit_writer;

-- The anti-join scan is gone; the queue replaces its index.
DROP INDEX IF EXISTS events_audited_seq;
