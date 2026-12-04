-- Transactional event log: outbox, change feed and audit source (design D9).
CREATE TABLE events (
    seq       bigserial PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    drive_id  uuid,
    node_id   uuid,
    -- NULL for system actions (jobs).
    actor_id  text,
    kind      text NOT NULL,
    payload   jsonb NOT NULL DEFAULT '{}',
    -- Appended to the audit chain by the audit writer (decision A3).
    audited   boolean NOT NULL DEFAULT false,
    at        timestamptz NOT NULL DEFAULT now(),
    -- Writing transaction; the feed reads only below the safe watermark (decision A11).
    xid       xid8 NOT NULL DEFAULT pg_current_xact_id()
);

CREATE INDEX events_by_tenant ON events (tenant_id, seq);
CREATE INDEX events_audited ON events (tenant_id, seq) WHERE audited;
CREATE INDEX events_by_time ON events (at);
