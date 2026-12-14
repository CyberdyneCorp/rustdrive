-- Quotas and usage metering (change `quotas-usage-metering`, decision Q9): the tenant's plan
-- and limit, its usage counters and its users', and the daily usage snapshots.
--
-- `tenant_usage` is the hot row: every operation that adds or removes logical bytes (stored
-- versions, at their plaintext size, trash included) or reserves them (an unfinished resumable
-- upload's declared length) changes it in its own transaction, with a conditional update that
-- refuses to take stored plus reserved bytes over the effective limit. `user_usage` holds the
-- same counters per version creator, with the cap a tenant admin set. Lock order is always the
-- tenant row, then user rows in subject order.
--
-- `tenant_quotas` is the plan cache the plan sync (or an operator) writes; the effective limit
-- is `override_bytes`, else `plan_limit_bytes`; NULL is unlimited. `reconciled_at` NULL means
-- the counters were never recomputed from the tables (1301's zero rows): nothing is refused
-- and no level event is written until the first reconcile.
--
-- All four are tenant rows on the tenant's shard: the move manifest copies them (rule `Copy`,
-- purge `Rows`), so an online move publishes them and gets 1202's tracking trigger on each, and
-- the replication role may read them (1204).
--
-- Duration: four new, empty tables, their triggers and grants; milliseconds. The triggers lock
-- only the new tables.
SET LOCAL lock_timeout = '10s';

CREATE TABLE tenant_quotas (
    tenant_id              uuid PRIMARY KEY REFERENCES tenants (id),
    -- The resolved plan; NULL until the first plan sync of a migrated tenant.
    plan                   text CHECK (plan ~ '^[a-z0-9][a-z0-9_.-]{0,63}$'),
    plan_status            text NOT NULL DEFAULT 'fallback'
                           CHECK (plan_status IN ('entitled', 'operator', 'fallback',
                                                  'unknown_plan', 'unauthorized')),
    entitlement_id         text,
    entitlement_expires_at timestamptz,
    plan_limit_bytes       bigint CHECK (plan_limit_bytes >= 0),
    synced_at              timestamptz,
    sync_error             text CHECK (char_length(sync_error) <= 512),
    sync_failures          integer NOT NULL DEFAULT 0 CHECK (sync_failures >= 0),
    override_bytes         bigint CHECK (override_bytes >= 0),
    override_reason        text CHECK (char_length(override_reason) BETWEEN 1 AND 512),
    override_by            text,
    override_at            timestamptz,
    updated_at             timestamptz NOT NULL DEFAULT now(),
    CHECK ((override_bytes IS NULL) = (override_reason IS NULL))
);

CREATE TABLE tenant_usage (
    tenant_id      uuid PRIMARY KEY REFERENCES tenants (id),
    logical_bytes  bigint NOT NULL DEFAULT 0 CHECK (logical_bytes >= 0),
    reserved_bytes bigint NOT NULL DEFAULT 0 CHECK (reserved_bytes >= 0),
    -- The day's highest logical bytes; the daily snapshot resets it.
    peak_bytes     bigint NOT NULL DEFAULT 0 CHECK (peak_bytes >= 0),
    level          smallint NOT NULL DEFAULT 0 CHECK (level BETWEEN 0 AND 100),
    reconciled_at  timestamptz,
    updated_at     timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE user_usage (
    tenant_id      uuid NOT NULL REFERENCES tenants (id),
    subject_id     text NOT NULL CHECK (length(subject_id) >= 1),
    logical_bytes  bigint NOT NULL DEFAULT 0 CHECK (logical_bytes >= 0),
    reserved_bytes bigint NOT NULL DEFAULT 0 CHECK (reserved_bytes >= 0),
    cap_bytes      bigint CHECK (cap_bytes >= 0),
    cap_set_by     text,
    cap_set_at     timestamptz,
    level          smallint NOT NULL DEFAULT 0 CHECK (level BETWEEN 0 AND 100),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, subject_id)
);

-- One row per tenant and UTC day, written by the reconcile after the day ended.
CREATE TABLE usage_snapshots (
    tenant_id      uuid NOT NULL REFERENCES tenants (id),
    day            date NOT NULL,
    logical_bytes  bigint NOT NULL CHECK (logical_bytes >= 0),
    peak_bytes     bigint NOT NULL CHECK (peak_bytes >= 0),
    reserved_bytes bigint NOT NULL CHECK (reserved_bytes >= 0),
    physical_bytes bigint NOT NULL CHECK (physical_bytes >= 0),
    versions       bigint NOT NULL CHECK (versions >= 0),
    plan           text,
    limit_bytes    bigint CHECK (limit_bytes >= 0),
    taken_at       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, day)
);

-- 1202's tracking trigger on the new published tables (their primary keys, tenant first).
DO $$
DECLARE
    v_table   text;
    v_columns text;
BEGIN
    FOREACH v_table IN ARRAY ARRAY[
        'tenant_quotas', 'tenant_usage', 'user_usage', 'usage_snapshots'
    ] LOOP
        SELECT string_agg(quote_literal(a.attname), ', ' ORDER BY k.ord)
        INTO v_columns
        FROM pg_index i
        CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k (attnum, ord)
        JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
        WHERE i.indrelid = format('public.%I', v_table)::regclass AND i.indisprimary;
        EXECUTE format(
            'CREATE TRIGGER rustdrive_move_track_applied AFTER INSERT OR UPDATE OR DELETE ON %I '
            'FOR EACH ROW EXECUTE FUNCTION rustdrive_move_track_applied(%L, %s)',
            v_table, 'tenant_id', v_columns);
        EXECUTE format(
            'ALTER TABLE %I ENABLE REPLICA TRIGGER rustdrive_move_track_applied', v_table);
    END LOOP;
END
$$;

-- The replication role reads the new published tables too (a no-op without the role).
SELECT rustdrive_grant_replication();
