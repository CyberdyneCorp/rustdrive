-- Phase 9 (online tenant move, decisions L9 and L11): this shard's part in online moves.
--
-- One row per online move this shard takes part in, written when the move's `preparing` step
-- creates its replication objects and deleted by the teardown of this side, so a shard knows
-- its publications, subscriptions and slots without the catalog (the replication janitor and
-- a catalog restored from backup rely on it):
--
--   role              source (holds the publication and the slots) or destination (holds the
--                     subscription and the applied-key log)
--   subscription_oid  the subscription's OID on the destination, recorded on both sides once
--                     known: it names the table-sync slots (`pg_<oid>_sync_<relid>_<sysid>`)
--                     the source must drop, and the replication origin (`pg_<oid>`)
--   tracking          destination only: the replica trigger of 1202 logs applied rows into
--                     `move_applied_keys` (set when verification pass 1 starts, L8, L15)
--
-- While a row exists, `rustdrive migrate` refuses to change this shard's schema (L9) and the
-- departed purge leaves the tenant's rows alone (L11).
--
-- Duration: a new, empty table; milliseconds.
CREATE TABLE move_replication (
    move_id          uuid PRIMARY KEY,
    tenant_id        uuid NOT NULL,
    role             text NOT NULL CHECK (role IN ('source', 'destination')),
    subscription_oid oid,
    tracking         boolean NOT NULL DEFAULT false,
    created_at       timestamptz NOT NULL DEFAULT now(),
    CHECK (role = 'destination' OR NOT tracking)
);

-- The tracking trigger (1202) and the purge guard look moves up by tenant.
CREATE INDEX move_replication_tenant ON move_replication (tenant_id);
