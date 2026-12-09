-- Phase 8 (tenant sharding, decisions T3, T9 and T17): an event is chained once per tenant,
-- the audit queue is keyed by tenant, and imported events are marked and not queued.
--
-- `audit_log`: the per-database unique key on `event_seq` is replaced by the
-- `(tenant_id, event_seq)` index 1103 built concurrently.
--
-- `audit_pending` gains `tenant_id`, so the writer joins `events` on both columns. Its key is
-- `(event_seq, tenant_id)`: the writer reads the queue in `event_seq` order with a LIMIT, and
-- this order lets that read stop after one batch instead of sorting the whole queue.
--
-- Events inserted in a transaction that set `rustdrive.tenant_import = 'on'` (the mover's
-- copy, T17) are forced to `moved_in = true` (1102), whatever the copy projected, so the
-- webhook dispatcher, the decision-cache invalidator and the revocation follower never treat
-- them as new. The audit enqueue trigger skips `moved_in` events: the source shard chained
-- them already.
--
-- Duration: milliseconds. The queue holds only unchained events (normally a few hundred
-- rows). The constraint swap and the trigger changes take ACCESS EXCLUSIVE locks on
-- `audit_log` and `events`, held until commit; only when 1103's concurrent build was
-- interrupted is that index built here instead, blocking reads and writes of `audit_log` for
-- the build (see 1103 for its duration). Like 1102, a lock not granted within 10 s fails the
-- migration instead of queueing every later reader behind it; it can be retried.
SET LOCAL lock_timeout = '10s';

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_index
        WHERE indexrelid = to_regclass('audit_log_tenant_event_seq_key')
          AND indisvalid AND indisready
    ) THEN
        DROP INDEX IF EXISTS audit_log_tenant_event_seq_key;
        CREATE UNIQUE INDEX audit_log_tenant_event_seq_key ON audit_log (tenant_id, event_seq);
    END IF;
END
$$;

-- Row triggers do not fire on ALTER.
ALTER TABLE audit_log
    DROP CONSTRAINT audit_log_event_seq_key,
    ADD CONSTRAINT audit_log_tenant_event_seq_key UNIQUE USING INDEX audit_log_tenant_event_seq_key;

ALTER TABLE audit_pending ADD COLUMN tenant_id uuid;

-- Before this phase `events.seq` is unique per database, so each row matches one event.
UPDATE audit_pending p SET tenant_id = e.tenant_id
FROM events e
WHERE e.seq = p.event_seq;

-- A queue row without its event could never be chained (the writer joins `events`).
DELETE FROM audit_pending WHERE tenant_id IS NULL;

ALTER TABLE audit_pending
    ALTER COLUMN tenant_id SET NOT NULL,
    DROP CONSTRAINT audit_pending_pkey,
    ADD CONSTRAINT audit_pending_pkey PRIMARY KEY (event_seq, tenant_id);

-- The mover sets `rustdrive.tenant_import` transaction-locally (`set_config(..., true)`). A
-- role that inserts events can already insert them with `moved_in = true` or
-- `audited = false`, so honouring the setting grants nothing new. The WHEN clause keeps the
-- ordinary insert path free of a PL/pgSQL call.
CREATE FUNCTION events_mark_imported() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    NEW.moved_in := true;
    RETURN NEW;
END
$$;

CREATE TRIGGER events_mark_imported BEFORE INSERT ON events
    FOR EACH ROW WHEN (current_setting('rustdrive.tenant_import', true) = 'on')
    EXECUTE FUNCTION events_mark_imported();

-- An imported event is `moved_in` (above), so the enqueue trigger's WHEN skips it; the early
-- return stays as a second guard.
CREATE OR REPLACE FUNCTION audit_enqueue() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp AS $$
BEGIN
    IF current_setting('rustdrive.tenant_import', true) = 'on' THEN
        RETURN NULL;
    END IF;
    INSERT INTO audit_pending (tenant_id, event_seq) VALUES (NEW.tenant_id, NEW.seq);
    RETURN NULL;
END
$$;

DROP TRIGGER events_audit_enqueue ON events;
CREATE TRIGGER events_audit_enqueue AFTER INSERT ON events
    FOR EACH ROW WHEN (NEW.audited AND NOT NEW.moved_in) EXECUTE FUNCTION audit_enqueue();
