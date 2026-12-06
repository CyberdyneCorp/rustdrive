-- Audit checkpoint anchoring (phase 6, decisions C1, C13 and C14).
--
-- `audit_checkpoints` stays append-only and the audit writer does not change: anchors live in
-- their own table, written by the API role, with no foreign key into the audit tables.
-- Verification never trusts these rows; it finds anchors on the gateway by tags and owner.
CREATE TABLE audit_anchoring (
    tenant_id        uuid PRIMARY KEY REFERENCES tenants (id),
    enabled          boolean NOT NULL DEFAULT false,
    interval_minutes integer NOT NULL DEFAULT 60 CHECK (interval_minutes BETWEEN 15 AND 10080),
    updated_by       text,
    updated_at       timestamptz
);

-- The `audit.anchor_scan` singleton reads the tenants with anchoring on.
CREATE INDEX audit_anchoring_enabled ON audit_anchoring (tenant_id) WHERE enabled;

-- The anchor of one signed checkpoint: at most one per checkpoint.
CREATE TABLE audit_anchors (
    tenant_id      uuid NOT NULL REFERENCES tenants (id),
    checkpoint_seq bigint NOT NULL CHECK (checkpoint_seq >= 1),
    state          text NOT NULL DEFAULT 'pending' CHECK (state IN (
                       'pending', 'submitted', 'confirmed', 'failed', 'skipped_no_credits')),
    item_id        text CHECK (item_id ~ '^[A-Za-z0-9_-]{43}$'),
    bundle_tx      text CHECK (bundle_tx ~ '^[A-Za-z0-9_-]{43}$'),
    cost           bigint NOT NULL DEFAULT 0 CHECK (cost >= 0),
    submitted_at   timestamptz,
    confirmed_at   timestamptz,
    PRIMARY KEY (tenant_id, checkpoint_seq),
    CHECK (state <> 'confirmed' OR (item_id IS NOT NULL AND confirmed_at IS NOT NULL))
);
