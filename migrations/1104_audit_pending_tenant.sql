-- Phase 8 (tenant sharding, decisions T3 and T9): the audit queue is keyed by tenant, and
-- imported events are not queued.
--
-- `audit_pending` gains `tenant_id` (key `(tenant_id, event_seq)`), so the writer joins
-- `events` on both columns. The enqueue trigger skips events a move imported (`moved_in`,
-- 1102: already chained on the source) and returns early in a transaction that set
-- `rustdrive.tenant_import = 'on'` (the mover's copy, decision T17).
--
-- Duration: the queue holds only unchained events (normally a few hundred rows), so the
-- back-fill and the key swap take milliseconds.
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
    ADD CONSTRAINT audit_pending_pkey PRIMARY KEY (tenant_id, event_seq);

-- The mover sets `rustdrive.tenant_import` transaction-locally (`set_config(..., true)`). A
-- role that inserts events can already insert them with `audited = false`, so honouring the
-- setting grants nothing new.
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
