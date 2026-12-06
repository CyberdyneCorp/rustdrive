-- A tenant's egress allowlist (phase 5, decision C6), for webhooks and hook `http-fetch`. Its
-- own table, so the phase-1 `tenants` row and `TenantRepo` do not change. No row, or a NULL
-- `allowlist`, allows every public host; an empty array allows none. Entries are lower-case
-- host names or `*.suffix` (`HostPattern`).
CREATE TABLE tenant_egress (
    tenant_id  uuid PRIMARY KEY REFERENCES tenants (id),
    allowlist  text[] CHECK (cardinality(allowlist) <= 200),
    updated_by text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);
