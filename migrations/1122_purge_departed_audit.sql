-- Phase 8 (tenant sharding, decision T18): deleting the audit chain of a tenant that left.
--
-- A moved tenant's rows stay on the source shard, inert behind the gate, for
-- `move.source_retention_hours`; then `tenants.departed_purge` deletes them. The audit tables
-- are append-only for every role (0100's triggers) and the API role may not delete them, so
-- their rows go through `rustdrive_purge_departed_audit(tenant, retention, limit)`, a definer
-- function owned by the schema owner and granted to `rustdrive_api`. It refuses (SQLSTATE
-- 42501) unless `rustdrive_departed_purgeable(tenant, retention)` (1121) holds: the tenant is
-- `importing` or `departed` on this shard, and either the shard never served it (an aborted
-- move's partial copy; the chain lives on the source) or it departed longer ago than the
-- retention, and never less than an hour ago. 1121 makes the residency facts behind that
-- predicate (state transitions, `ever_served`, `departed_at`) unforgeable by the API role, so
-- no role gains DELETE on a live chain. It deletes at most `limit` rows per call, the signed
-- checkpoints first (they reference the entries), then queued events and entries from the
-- newest down, and returns how many it deleted; 0 means nothing is left.
--
-- The DELETE triggers of `audit_log` and `audit_checkpoints` now let exactly these deletions
-- through: the function sets `rustdrive.audit_purge` to the tenant for its own statements,
-- and the trigger re-checks the predicate for every row's tenant (at the one-hour floor).
-- Anyone else's DELETE fails as before (no role but the owner has the DELETE privilege, and
-- the owner's DELETE without the setting, or of a tenant the predicate refuses, is refused by
-- the trigger). UPDATE and TRUNCATE stay refused for everyone; the UPDATE trigger keeps its
-- name `*_immutable`.
--
-- Duration: function and trigger definitions only; milliseconds. Recreating the triggers
-- takes ACCESS EXCLUSIVE locks on the two audit tables, held until commit; like 1104, a lock
-- not granted within 10 s fails the migration instead of queueing every later query behind it.
SET LOCAL lock_timeout = '10s';

CREATE FUNCTION audit_reject_delete() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    IF current_setting('rustdrive.audit_purge', true) = OLD.tenant_id::text
       AND rustdrive_departed_purgeable(OLD.tenant_id, interval '0') THEN
        RETURN OLD;
    END IF;
    RAISE EXCEPTION '% on % is not allowed: the audit log is append-only', TG_OP, TG_TABLE_NAME
        USING ERRCODE = 'insufficient_privilege';
END
$$;

DROP TRIGGER audit_log_immutable ON audit_log;
CREATE TRIGGER audit_log_immutable BEFORE UPDATE ON audit_log
    FOR EACH ROW EXECUTE FUNCTION audit_reject_change();
CREATE TRIGGER audit_log_purge_only BEFORE DELETE ON audit_log
    FOR EACH ROW EXECUTE FUNCTION audit_reject_delete();

DROP TRIGGER audit_checkpoints_immutable ON audit_checkpoints;
CREATE TRIGGER audit_checkpoints_immutable BEFORE UPDATE ON audit_checkpoints
    FOR EACH ROW EXECUTE FUNCTION audit_reject_change();
CREATE TRIGGER audit_checkpoints_purge_only BEFORE DELETE ON audit_checkpoints
    FOR EACH ROW EXECUTE FUNCTION audit_reject_delete();

CREATE FUNCTION rustdrive_purge_departed_audit(
    p_tenant uuid,
    p_retention interval,
    p_limit integer
)
RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp AS $$
DECLARE
    resident text;
    deleted bigint := 0;
    n bigint;
BEGIN
    IF p_tenant IS NULL OR p_limit IS NULL OR p_limit < 1
       OR p_retention IS NULL OR p_retention < interval '0' THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid audit purge arguments';
    END IF;
    -- FOR SHARE: a concurrent change of the residency waits for this transaction.
    SELECT state INTO resident FROM tenant_residency WHERE tenant_id = p_tenant FOR SHARE;
    IF NOT rustdrive_departed_purgeable(p_tenant, p_retention) THEN
        RAISE EXCEPTION USING
            ERRCODE = '42501',
            MESSAGE = 'audit rows may be purged only for a tenant that departed this shard',
            DETAIL = format('tenant %s is %s here', p_tenant, coalesce(resident, 'unknown'));
    END IF;

    PERFORM set_config('rustdrive.audit_purge', p_tenant::text, true);

    DELETE FROM audit_checkpoints c
    USING (SELECT seq FROM audit_checkpoints WHERE tenant_id = p_tenant
           ORDER BY seq DESC LIMIT p_limit) d
    WHERE c.tenant_id = p_tenant AND c.seq = d.seq;
    GET DIAGNOSTICS n = ROW_COUNT;
    deleted := deleted + n;

    IF deleted < p_limit THEN
        DELETE FROM audit_pending q
        USING (SELECT event_seq FROM audit_pending WHERE tenant_id = p_tenant
               LIMIT p_limit - deleted) d
        WHERE q.tenant_id = p_tenant AND q.event_seq = d.event_seq;
        GET DIAGNOSTICS n = ROW_COUNT;
        deleted := deleted + n;
    END IF;

    -- Entries only once no checkpoint is left to reference them.
    IF deleted < p_limit THEN
        DELETE FROM audit_log l
        USING (SELECT seq FROM audit_log WHERE tenant_id = p_tenant
               ORDER BY seq DESC LIMIT p_limit - deleted) d
        WHERE l.tenant_id = p_tenant AND l.seq = d.seq;
        GET DIAGNOSTICS n = ROW_COUNT;
        deleted := deleted + n;
    END IF;

    PERFORM set_config('rustdrive.audit_purge', '', true);
    RETURN deleted;
END
$$;

REVOKE ALL ON FUNCTION rustdrive_purge_departed_audit(uuid, interval, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION rustdrive_purge_departed_audit(uuid, interval, integer)
    TO rustdrive_api;
