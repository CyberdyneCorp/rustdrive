-- Periodic audit-chain verification (phase 7, decision S14): how far the `audit.verify`
-- singleton has verified each tenant's chain, so each run starts where the last one stopped.
--
-- Written by the API role over `database.url`; like `audit_anchoring` it has no foreign key
-- into the append-only audit tables, and verification never trusts it beyond the position:
-- `verified_hash` pins the entry the next run links to, so an edit of that entry is caught.
CREATE TABLE audit_verify_progress (
    tenant_id      uuid PRIMARY KEY REFERENCES tenants (id),
    -- The newest entry verified that a signed checkpoint covers; 0 before the first one.
    verified_seq   bigint NOT NULL DEFAULT 0 CHECK (verified_seq >= 0),
    verified_hash  bytea,
    -- When a run last passed.
    verified_at    timestamptz,
    status         text NOT NULL CHECK (status IN ('ok', 'failed')),
    -- The first sequence that failed and why (a `rustdrive_audit_verify_failures_total` reason).
    failed_seq     bigint CHECK (failed_seq >= 1),
    failure_reason text CHECK (failure_reason IN (
                       'hash', 'link', 'missing', 'checkpoint', 'coverage', 'other')),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    CHECK ((verified_seq = 0) = (verified_hash IS NULL)),
    CHECK ((status = 'failed') = (failed_seq IS NOT NULL AND failure_reason IS NOT NULL)),
    CHECK (status = 'failed' OR (failed_seq IS NULL AND failure_reason IS NULL))
);
