-- Background job queue (SKIP LOCKED claims with leases).
CREATE TABLE jobs (
    tenant_id    uuid NOT NULL REFERENCES tenants (id),
    id           uuid NOT NULL,
    kind         text NOT NULL,
    payload      jsonb NOT NULL DEFAULT '{}',
    state        text NOT NULL DEFAULT 'queued'
                 CHECK (state IN ('queued', 'running', 'succeeded', 'dead')),
    attempts     integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts integer NOT NULL CHECK (max_attempts >= 1),
    run_at       timestamptz NOT NULL DEFAULT now(),
    locked_by    text,
    locked_until timestamptz,
    last_error   text,
    -- At most one queued or running job per (tenant_id, kind, dedup_key).
    dedup_key    text,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    CHECK ((state = 'running') = (locked_by IS NOT NULL))
);

CREATE INDEX jobs_due ON jobs (run_at) WHERE state = 'queued';
CREATE INDEX jobs_leases ON jobs (kind, locked_until) WHERE state = 'running';
CREATE INDEX jobs_listing ON jobs (tenant_id, state, kind);
CREATE UNIQUE INDEX jobs_dedup ON jobs (tenant_id, kind, dedup_key)
    WHERE dedup_key IS NOT NULL AND state IN ('queued', 'running');
