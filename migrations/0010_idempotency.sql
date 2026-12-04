-- Stored responses for Idempotency-Key retries: JSON create responses only (decision A14).
CREATE TABLE idempotency_keys (
    tenant_id    uuid NOT NULL REFERENCES tenants (id),
    actor_id     text NOT NULL,
    key          text NOT NULL CHECK (length(key) BETWEEN 1 AND 255),
    request_hash bytea NOT NULL,
    status       smallint NOT NULL,
    content_type text NOT NULL,
    body         bytea NOT NULL CHECK (octet_length(body) <= 65536),
    created_at   timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, actor_id, key)
);

CREATE INDEX idempotency_keys_expiry ON idempotency_keys (expires_at);
