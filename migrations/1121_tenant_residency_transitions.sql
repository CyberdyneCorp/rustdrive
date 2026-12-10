-- Phase 8 (tenant sharding, decisions T5 and T18): residency changes the API role cannot fake.
--
-- The departed purge (1122) deletes a tenant's audit chain from a shard on the strength of the
-- shard's `tenant_residency` row (1105). `rustdrive_api` writes that table (0100's default
-- privileges; the tenant mover changes residency with plain statements, and 1105's trigger
-- inserts the row of every tenant provisioned here), so the row alone proves nothing. This
-- trigger makes the facts the purge relies on unforgeable for every role but the table's owner
-- and superusers (who could drop the trigger anyway):
--
--   transitions  only these state changes:   importing -> active | departed
--                                            active    -> fenced
--                                            fenced    -> active | departed
--                                            departed  -> importing
--                a new row is `importing` (a move begins) or `active` (a tenant provisioned
--                here), and no row is ever deleted.
--   ever_served  set once the shard held the tenant `active` or `fenced`; never cleared.
--   departed_at  stamped with `now()` when the tenant leaves (`fenced` -> `departed`); an
--                aborted import (`importing` -> `departed`) keeps the earlier stamp.
--   changed_at   `now()` whenever the state changes; never written by the caller.
--
-- `rustdrive_departed_purgeable(tenant, retention)` is the one predicate the purge applies, in
-- SQL (1122) and in the mover: the tenant is `importing` or `departed` here, and either this
-- shard never served it (an aborted move's partial copy: the chain lives on the source) or it
-- left longer ago than the retention, and never less than an hour ago whatever the caller
-- passes. A role that can only drive the legal transitions can make a tenant depart (the move
-- does exactly that), but its audit chain then survives the retention, a fact recorded by the
-- database itself.
--
-- `rustdrive_hold_residency(tenant)`: the tenant's state on this shard, its row locked
-- `FOR SHARE` until the caller's transaction ends. The mover copies inside such a transaction
-- on both shards, so no residency change (an abort, an unfence) can slip between the check and
-- the commit. A definer function, so the audit writer, which may only read the table, can hold
-- it too.
--
-- Duration: two columns with constant defaults (no rewrite), one `UPDATE` of one row per tenant,
-- function and trigger definitions. `ALTER TABLE` takes an ACCESS EXCLUSIVE lock on
-- `tenant_residency`, which every tenant transaction reads through the gate (1106): like 1104, a
-- lock not granted within 10 s fails the migration instead of queueing every request behind it.
SET LOCAL lock_timeout = '10s';

ALTER TABLE tenant_residency
    ADD COLUMN ever_served boolean NOT NULL DEFAULT false,
    ADD COLUMN departed_at timestamptz;

-- Every tenant here before this migration was provisioned here (1105) or, if departed, left.
UPDATE tenant_residency
SET ever_served = state <> 'importing',
    departed_at = CASE WHEN state = 'departed' THEN changed_at END;

-- The current role owns `tenant_residency` (or is a superuser): it is trusted with the table.
CREATE FUNCTION rustdrive_residency_trusted() RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT r.rolsuper OR pg_has_role(current_user, c.relowner, 'MEMBER')
    FROM pg_roles r, pg_class c
    WHERE r.rolname = current_user AND c.oid = 'public.tenant_residency'::regclass
$$;

CREATE FUNCTION tenant_residency_guard() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    IF rustdrive_residency_trusted() THEN
        IF TG_OP = 'DELETE' THEN
            RETURN OLD;
        END IF;
        NEW.ever_served := NEW.ever_served OR NEW.state IN ('active', 'fenced');
        IF NEW.state = 'departed' AND NEW.departed_at IS NULL THEN
            NEW.departed_at := NEW.changed_at;
        END IF;
        RETURN NEW;
    END IF;

    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION USING ERRCODE = '42501',
            MESSAGE = 'a tenant''s residency is never deleted';
    END IF;
    IF TG_OP = 'INSERT' THEN
        IF NEW.state NOT IN ('importing', 'active') THEN
            RAISE EXCEPTION USING ERRCODE = '42501',
                MESSAGE = format('a tenant cannot start %s on a shard', NEW.state);
        END IF;
        NEW.ever_served := NEW.state = 'active';
        NEW.departed_at := NULL;
        NEW.changed_at := now();
        RETURN NEW;
    END IF;

    IF NEW.tenant_id <> OLD.tenant_id
       OR NOT (NEW.state = OLD.state
               OR (OLD.state, NEW.state) IN (('importing', 'active'), ('importing', 'departed'),
                                             ('active', 'fenced'), ('fenced', 'active'),
                                             ('fenced', 'departed'), ('departed', 'importing')))
    THEN
        RAISE EXCEPTION USING ERRCODE = '42501',
            MESSAGE = format('residency cannot change from %s to %s', OLD.state, NEW.state);
    END IF;
    NEW.ever_served := OLD.ever_served OR NEW.state IN ('active', 'fenced');
    NEW.departed_at := CASE WHEN OLD.state = 'fenced' AND NEW.state = 'departed'
                            THEN now() ELSE OLD.departed_at END;
    NEW.changed_at := CASE WHEN NEW.state = OLD.state THEN OLD.changed_at ELSE now() END;
    RETURN NEW;
END
$$;

CREATE TRIGGER tenant_residency_guard BEFORE INSERT OR UPDATE OR DELETE ON tenant_residency
    FOR EACH ROW EXECUTE FUNCTION tenant_residency_guard();

CREATE FUNCTION rustdrive_departed_purgeable(p_tenant uuid, p_retention interval)
RETURNS boolean
LANGUAGE sql STABLE SET search_path = public, pg_temp AS $$
    SELECT coalesce((
        SELECT r.state IN ('importing', 'departed')
               AND (NOT r.ever_served
                    OR r.departed_at <= now() - greatest(p_retention, interval '1 hour'))
        FROM tenant_residency r
        WHERE r.tenant_id = p_tenant
    ), false)
$$;

CREATE FUNCTION rustdrive_hold_residency(p_tenant uuid) RETURNS text
LANGUAGE sql SECURITY DEFINER SET search_path = public, pg_temp AS $$
    SELECT state FROM tenant_residency WHERE tenant_id = p_tenant FOR SHARE
$$;

REVOKE ALL ON FUNCTION rustdrive_hold_residency(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION rustdrive_hold_residency(uuid)
    TO rustdrive_api, rustdrive_audit_writer;
