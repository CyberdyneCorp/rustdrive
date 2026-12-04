-- Relationship writes waiting for delivery to the ReBAC graph (design D-2.4, decisions B3, B4).
-- A use case enqueues a batch in the same transaction as its domain rows; the request path
-- delivers it after commit, and the relay singleton delivers what a crash left pending, in id
-- order.
CREATE TABLE relationship_outbox (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id    uuid NOT NULL REFERENCES tenants (id),
    -- The batch: at most 100 non-contradictory write and delete operations.
    payload      jsonb NOT NULL,
    state        text NOT NULL DEFAULT 'pending'
                 CHECK (state IN ('pending', 'delivered', 'cancelled')),
    attempts     integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_error   text,
    created_at   timestamptz NOT NULL DEFAULT now(),
    delivered_at timestamptz,
    CHECK ((state = 'delivered') = (delivered_at IS NOT NULL))
);

-- The relay claims the oldest pending entries.
CREATE INDEX relationship_outbox_pending ON relationship_outbox (id) WHERE state = 'pending';
CREATE INDEX relationship_outbox_by_tenant ON relationship_outbox (tenant_id, id);
-- Delivered and cancelled entries are pruned by age.
CREATE INDEX relationship_outbox_done ON relationship_outbox (created_at) WHERE state <> 'pending';

-- Progress of the one-off rebac_backfill job, which writes the graph tuples of phase-1 drives
-- and nodes (decision B3). One row per tenant and step; `after_id` is the last id written, so
-- the job resumes where it stopped.
CREATE TABLE rebac_backfill_progress (
    tenant_id    uuid NOT NULL REFERENCES tenants (id),
    step         text NOT NULL CHECK (step IN ('drives', 'nodes', 'grants')),
    after_id     uuid,
    done         boolean NOT NULL DEFAULT false,
    updated_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, step)
);
