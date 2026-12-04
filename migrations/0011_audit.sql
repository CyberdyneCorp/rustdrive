-- Hash-chained audit log, appended only by the singleton audit writer (decision A3).
-- Database roles and grants (append for the writer, read for the API) are added by the audit
-- stream in 0100-0109.
CREATE TABLE audit_log (
    tenant_id  uuid NOT NULL REFERENCES tenants (id),
    -- Contiguous per tenant, starting at 1.
    seq        bigint NOT NULL CHECK (seq >= 1),
    event_seq  bigint NOT NULL UNIQUE,
    prev_hash  bytea NOT NULL,
    entry_hash bytea NOT NULL,
    actor_id   text,
    action     text NOT NULL,
    target     text,
    payload    jsonb NOT NULL DEFAULT '{}',
    at         timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, seq)
);

-- Signed chain heads (Ed25519 through the KMS).
CREATE TABLE audit_checkpoints (
    tenant_id  uuid NOT NULL,
    seq        bigint NOT NULL,
    entry_hash bytea NOT NULL,
    signature  bytea NOT NULL,
    kms_key_id text NOT NULL,
    at         timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, seq),
    FOREIGN KEY (tenant_id, seq) REFERENCES audit_log (tenant_id, seq)
);
