-- Tenant moves (phase 8, decision T16): one row per move, driven step by step by the
-- `tenants.mover` catalog singleton. Every step is idempotent and recorded here, so a mover
-- that dies is resumed by another node after its lease ends. Move history is the only catalog
-- state that cannot be rebuilt from the shards.
CREATE TABLE tenant_moves (
    id               uuid PRIMARY KEY,
    tenant_id        uuid NOT NULL REFERENCES tenant_placements (tenant_id),
    from_shard       text NOT NULL REFERENCES shards (id),
    to_shard         text NOT NULL REFERENCES shards (id),
    -- Phase 8 ships the fenced move; the online move is phase 9.
    mode             text NOT NULL DEFAULT 'fenced' CHECK (mode IN ('fenced', 'online')),
    step             text NOT NULL DEFAULT 'planned' CHECK (step IN (
                         'planned', 'preparing', 'fencing', 'draining', 'copying',
                         'verifying', 'cutting_over', 'cleanup_pending', 'done', 'aborted')),
    -- The node executing the current step, and until when it may.
    lease_owner      text CHECK (char_length(lease_owner) BETWEEN 1 AND 256),
    lease_until      timestamptz,
    estimate_seconds bigint CHECK (estimate_seconds >= 0),
    fenced_at        timestamptz,
    -- Per-table counts and checksums, audit heads; kept when verification fails.
    verification     jsonb,
    -- Why the move aborted; never content.
    error            text CHECK (char_length(error) <= 2048),
    started_by       text NOT NULL CHECK (char_length(started_by) BETWEEN 1 AND 256),
    started_at       timestamptz NOT NULL DEFAULT now(),
    finished_at      timestamptz,
    CHECK (from_shard <> to_shard),
    CHECK ((lease_owner IS NULL) = (lease_until IS NULL)),
    CHECK ((finished_at IS NOT NULL) = (step IN ('done', 'aborted')))
);

-- One unfinished move per tenant.
CREATE UNIQUE INDEX tenant_moves_one_active ON tenant_moves (tenant_id) WHERE finished_at IS NULL;
-- The mover's work list: unfinished moves by lease expiry.
CREATE INDEX tenant_moves_unfinished ON tenant_moves (lease_until) WHERE finished_at IS NULL;
