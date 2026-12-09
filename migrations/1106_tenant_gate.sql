-- Phase 8 (tenant sharding, decision T5): the tenant gate, enforced by the shard itself.
--
-- Every tenant-bound transaction calls `rustdrive_enter_tenant(tenant, epoch)` right after
-- BEGIN. It takes the tenant's gate lock in shared mode for the rest of the transaction
-- (advisory namespace 0x52440005 = 1380188165; shared locks never conflict, so transactions of
-- one tenant never wait on each other), then reads the tenant's residency (1105):
--
--   active, at the caller's epoch or a later one   rustdrive.tenant is set for the
--                                                  transaction; returns 'active'
--   fenced                                         the transaction becomes read-only: reads
--                                                  proceed, the first write fails with
--                                                  SQLSTATE 25006 (tenant_moving); returns
--                                                  'fenced'
--   importing, departed, missing, or active at an
--   earlier epoch than the caller's                raises SQLSTATE RD001 (tenant_not_here):
--                                                  the router re-reads the placement and
--                                                  retries once; nothing was written
--
-- Shard-bound writers (singletons, job claims, the audit writer, the webhook dispatcher, the
-- outbox relay) call `rustdrive_gate_tenant(tenant, allow_fenced)` per tenant in the
-- transaction that writes: it takes the same shared lock and answers whether they may write;
-- only the drain tasks pass `allow_fenced`.
--
-- The fence of a move (W2-MOVE-CORE) takes the lock exclusively, under a lock_timeout, with
--   SELECT pg_advisory_lock(1380188165, rustdrive_tenant_lock_key($1));
-- it waits for every gated transaction of the tenant in flight, holds new ones back while it
-- flips the residency row, and releases.
--
-- Duration: function definitions only; milliseconds.

-- The gate lock's key: the tenant ID's last 32 bits (random in UUIDv4 and UUIDv7 alike, where
-- the leading bits are a timestamp), so tenants rarely share a key. A shared key only makes
-- one tenant's fence wait for the other's transactions; it never lets anything through.
CREATE FUNCTION rustdrive_tenant_lock_key(p_tenant uuid) RETURNS integer
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT ('x' || right(replace(p_tenant::text, '-', ''), 8))::bit(32)::integer
$$;

CREATE FUNCTION rustdrive_enter_tenant(p_tenant uuid, p_epoch bigint) RETURNS text
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
DECLARE
    resident tenant_residency%ROWTYPE;
BEGIN
    PERFORM pg_advisory_xact_lock_shared(1380188165, rustdrive_tenant_lock_key(p_tenant));
    SELECT * INTO resident FROM tenant_residency WHERE tenant_id = p_tenant;
    IF FOUND AND resident.state = 'active' AND p_epoch <= resident.epoch THEN
        PERFORM set_config('rustdrive.tenant', p_tenant::text, true);
        RETURN 'active';
    END IF;
    IF FOUND AND resident.state = 'fenced' THEN
        PERFORM set_config('rustdrive.tenant', p_tenant::text, true);
        PERFORM set_config('transaction_read_only', 'on', true);
        RETURN 'fenced';
    END IF;
    RAISE EXCEPTION USING
        ERRCODE = 'RD001',
        MESSAGE = 'tenant_not_here',
        DETAIL = 'this shard does not hold the tenant';
END
$$;

CREATE FUNCTION rustdrive_gate_tenant(p_tenant uuid, p_allow_fenced boolean) RETURNS boolean
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
DECLARE
    resident_state text;
BEGIN
    PERFORM pg_advisory_xact_lock_shared(1380188165, rustdrive_tenant_lock_key(p_tenant));
    SELECT state INTO resident_state FROM tenant_residency WHERE tenant_id = p_tenant;
    RETURN coalesce(resident_state = 'active' OR (p_allow_fenced AND resident_state = 'fenced'), false);
END
$$;
