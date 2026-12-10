-- Phase 9 (online tenant move, decision L5): a replica identity holding `tenant_id` on every
-- published table.
--
-- A publication that publishes `UPDATE` and `DELETE` with a row filter requires the filter's
-- columns in the table's replica identity; otherwise every `UPDATE` or `DELETE` on the table
-- fails on the source while the publication exists, for every tenant of the shard. The default
-- replica identity is the primary key, which holds `tenant_id` everywhere but in two tables
-- keyed by a globally unique value: `access_keys` (`key_id`, updated by every S3 request's
-- `last_used_at`) and `confirmation_tokens` (`token_hash`, marked used and purged). Each gets
-- a unique index on `(tenant_id, <key>)` as its replica identity; the primary key stays, as do
-- the lookups by key across tenants.
--
-- `online_schema.rs` checks that every table carrying 1202's tracking trigger has a replica
-- identity containing its tenant column; a later published table keyed without `tenant_id`
-- does the same as here.
--
-- Duration: two unique indexes built on small tables under a SHARE lock (their writes wait
-- for the build, milliseconds to seconds) and two catalog updates. A lock not granted within
-- 2 s fails the migration (run it again).
SET LOCAL lock_timeout = '2s';

CREATE UNIQUE INDEX access_keys_by_tenant_key ON access_keys (tenant_id, key_id);
ALTER TABLE access_keys REPLICA IDENTITY USING INDEX access_keys_by_tenant_key;

CREATE UNIQUE INDEX confirmation_tokens_by_tenant_token
    ON confirmation_tokens (tenant_id, token_hash);
ALTER TABLE confirmation_tokens
    REPLICA IDENTITY USING INDEX confirmation_tokens_by_tenant_token;
