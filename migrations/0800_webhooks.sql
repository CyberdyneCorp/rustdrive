-- Webhook subscriptions, deliveries and attempts (phase 5, decisions C1 and C8 to C11).
--
-- The signing secret is sealed under the tenant KEK with associated data (tenant, KEK version,
-- subscription ID), like an S3 secret (0701), and never read back to clients. A subscription
-- receives only events after `start_seq` (the safe watermark at creation). `generation` is the
-- newest delivery generation: 0 for the dispatcher, one more per replay.
CREATE TABLE webhook_subscriptions (
    tenant_id       uuid NOT NULL REFERENCES tenants (id),
    id              uuid NOT NULL,
    owner_id        text NOT NULL,
    target_url      text NOT NULL CHECK (char_length(target_url) BETWEEN 1 AND 2048),
    filter          jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(filter) = 'object'),
    secret_sealed   bytea NOT NULL,
    kek_version     integer NOT NULL CHECK (kek_version >= 1),
    status          text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'disabled')),
    disabled_reason text CHECK (disabled_reason IN ('owner', 'delivery_failures')),
    failing_since   timestamptz,
    start_seq       bigint NOT NULL CHECK (start_seq >= 0),
    generation      integer NOT NULL DEFAULT 0 CHECK (generation >= 0),
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    CHECK ((status = 'disabled') = (disabled_reason IS NOT NULL))
);

-- An owner's subscriptions, newest first (`GET /v1/webhooks`).
CREATE INDEX webhook_subscriptions_by_owner
    ON webhook_subscriptions (tenant_id, owner_id, created_at DESC, id DESC);
-- The dispatcher's match: the active subscriptions of a tenant.
CREATE INDEX webhook_subscriptions_active ON webhook_subscriptions (tenant_id)
    WHERE status = 'active';

-- One event's delivery to one subscription in one generation. The unique key makes the
-- dispatcher's and the replay's inserts idempotent (`ON CONFLICT DO NOTHING`), so a restart
-- never yields a second `webhook.deliver` job for the same delivery. `webhook_id` is
-- `msg_` + hex SHA-256(subscription ID || event seq), the same for every attempt and replay.
-- Events are purged by retention, so `event_seq` has no foreign key; the delivery log shows
-- the event's kind and node from the row itself.
CREATE TABLE webhook_deliveries (
    tenant_id       uuid NOT NULL,
    id              uuid NOT NULL,
    subscription_id uuid NOT NULL,
    event_seq       bigint NOT NULL,
    event_kind      text NOT NULL,
    node_id         uuid,
    generation      integer NOT NULL CHECK (generation >= 0),
    webhook_id      text NOT NULL CHECK (webhook_id ~ '^msg_[0-9a-f]{64}$'),
    state           text NOT NULL DEFAULT 'pending' CHECK (state IN (
                        'pending', 'delivered', 'skipped_unauthorized', 'blocked_egress',
                        'abandoned')),
    attempts        integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, subscription_id, event_seq, generation),
    FOREIGN KEY (tenant_id, subscription_id)
        REFERENCES webhook_subscriptions (tenant_id, id) ON DELETE CASCADE
);

-- The delivery log, newest first (`GET /v1/webhooks/{id}/deliveries`).
CREATE INDEX webhook_deliveries_log
    ON webhook_deliveries (tenant_id, subscription_id, created_at DESC, id DESC);
-- Disabling a subscription abandons its open deliveries.
CREATE INDEX webhook_deliveries_open ON webhook_deliveries (tenant_id, subscription_id)
    WHERE state = 'pending';
-- The `webhooks.retention` singleton runs across tenants (C20).
CREATE INDEX webhook_deliveries_retention ON webhook_deliveries (created_at);

-- Every attempt of a delivery. `error_class` is a class (`timeout`, `network`, `too_large`,
-- `http_status` or an egress block class), never an address or a response body.
CREATE TABLE webhook_attempts (
    tenant_id     uuid NOT NULL,
    delivery_id   uuid NOT NULL,
    attempt       integer NOT NULL CHECK (attempt >= 1),
    attempted_at  timestamptz NOT NULL DEFAULT now(),
    status        text NOT NULL CHECK (status IN (
                      'succeeded', 'failed', 'skipped_unauthorized', 'blocked_egress')),
    response_code integer CHECK (response_code BETWEEN 100 AND 599),
    error_class   text CHECK (char_length(error_class) BETWEEN 1 AND 64),
    PRIMARY KEY (tenant_id, delivery_id, attempt),
    FOREIGN KEY (tenant_id, delivery_id)
        REFERENCES webhook_deliveries (tenant_id, id) ON DELETE CASCADE
);

-- The `webhooks.retention` singleton runs across tenants (C20).
CREATE INDEX webhook_attempts_retention ON webhook_attempts (attempted_at);

-- The cluster-wide dispatcher's position in the event log (C9): one row and no tenant, because
-- one `webhooks.dispatch` singleton reads every tenant's events. `after_seq` is NULL until the
-- first run, which starts at the current watermark (no backfill).
CREATE TABLE webhook_dispatch_state (
    singleton  boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    after_seq  bigint CHECK (after_seq >= 0),
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO webhook_dispatch_state (singleton, after_seq) VALUES (true, NULL);
