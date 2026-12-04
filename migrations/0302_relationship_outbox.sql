-- Relationship writes waiting for delivery to the ReBAC graph (design D-2.4, decisions B3, B4).
-- A use case enqueues a batch in the same transaction as its domain rows; the request path
-- delivers it after commit, and the relay singleton delivers what a crash left pending, in id
-- order. A deliverer leases an entry first (lease_token, lease_until); an entry is claimable
-- only while no older pending entry of its tenant shares one of its `objects`, so changes to
-- one object reach the graph in commit order.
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
    -- The graph objects the batch changes ("type:uuid"), for the commit-order rule.
    objects      text[] NOT NULL CHECK (cardinality(objects) BETWEEN 1 AND 100),
    lease_token  uuid,
    lease_until  timestamptz,
    CHECK ((state = 'delivered') = (delivered_at IS NOT NULL)),
    CHECK ((lease_token IS NULL) = (lease_until IS NULL)),
    CHECK (state = 'pending' OR lease_token IS NULL)
);

-- The relay claims the oldest pending entries.
CREATE INDEX relationship_outbox_pending ON relationship_outbox (id) WHERE state = 'pending';
CREATE INDEX relationship_outbox_by_tenant ON relationship_outbox (tenant_id, id);
-- "Is an older pending entry of this tenant changing one of these objects?" The pending set
-- is small, so the overlap (`objects && $objects`) is filtered over this index.
CREATE INDEX relationship_outbox_pending_by_tenant ON relationship_outbox (tenant_id, id)
    WHERE state = 'pending';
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
