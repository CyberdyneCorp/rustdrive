-- Confirmation tokens of permanent or public actions (phase 6, decision C8).
--
-- Only the token's SHA-256 is stored. A token is bound to the tenant, the actor, the action,
-- the target (a file or folder ID) and the SHA-256 of the canonical JSON of the previewed
-- request; it is single-use and expires after `publishing.confirmation_ttl_seconds`. Lookups
-- are by hash across tenants: the caller compares every binding, the tenant included.
CREATE TABLE confirmation_tokens (
    token_hash  bytea PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    tenant_id   uuid NOT NULL REFERENCES tenants (id),
    actor       text NOT NULL,
    action      text NOT NULL CHECK (action IN ('arweave.archive', 'site.publish')),
    target      uuid NOT NULL,
    params_hash bytea NOT NULL CHECK (octet_length(params_hash) = 32),
    expires_at  timestamptz NOT NULL,
    used_at     timestamptz,
    created_at  timestamptz NOT NULL DEFAULT now()
);

-- The `confirmations.purge` singleton deletes tokens a day past expiry, across tenants.
CREATE INDEX confirmation_tokens_expiry ON confirmation_tokens (expires_at);
