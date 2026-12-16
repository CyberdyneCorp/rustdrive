-- Retention and legal hold (change `retention-legal-hold-worm`, decisions R5, R7, R8, R10):
-- the database refuses to delete preserved content, whatever the application checked.
--
-- The application asks the same coverage functions first (`RetentionRepo`), so a refusal
-- normally never gets here. These triggers are what stops a path that forgot to ask: they bind
-- every role, the API role `rustdrive_api` does not own the tables and cannot disable them
-- (0100), and a doubtful case counts as preserved.
--
--   nodes        BEFORE DELETE            a node under a hold, or with a version a held user
--                                         created
--   versions     BEFORE DELETE            a version under a hold
--   blobs        BEFORE UPDATE            erasing the wrapped key of a blob a preserved version
--                                         uses
--   tenant_keks  BEFORE UPDATE            destroying any key of a tenant with an active hold or
--                                         a minimum retention
--   legal_holds, legal_hold_targets,      anything but adding rows and lifting a hold once
--   tenant_retention
--
-- A refused deletion raises SQLSTATE RD002 (`retained`); a forbidden change of the hold tables
-- raises 42501.
--
-- Cascades. Deleting a node deletes its versions by ON DELETE CASCADE, and by then the node's
-- row, hence its path, is gone. So the trigger on `nodes` judges the node together with its
-- versions, and the trigger on `versions` lets a version pass when its node no longer exists:
-- the foreign key leaves that only to a node deleted in this transaction, which was judged.
--
-- Order. Each trigger reads the tenant's `tenant_retention` row FOR SHARE. Placing a hold takes
-- the row FOR UPDATE, so it waits for deletions in flight, and a deletion that waited for a hold
-- sees it: the lock is a statement of its own, and in a READ COMMITTED transaction the
-- trigger's next statement has a fresh snapshot (in one expression with the lock, the coverage
-- check would still read what was there before the wait). Under a stricter isolation level the
-- lock fails with a serialization error instead. With no hold and no retention the trigger
-- returns there. A missing row is not a reason to return: the coverage is then checked.
--
-- Moves. Where the tenant's residency (1105) is `importing` or `departed` every trigger passes:
-- a move clears its partial copy, and the departed purge the rows left behind. Replication
-- workers run with `session_replication_role = replica` and fire none of these triggers: the
-- source judged the deletion.
--
-- Clock. Only the database's clock counts: a hold's `released_at` is stamped here, and a lifted
-- hold still covers its content for 7 days against automatic deletion
-- (`rustdrive_release_grace`, R8); the callers that delete on a person's request, and the
-- triggers, pass no grace.
--
-- Duration: function and trigger definitions only; milliseconds. Each CREATE TRIGGER takes a
-- SHARE ROW EXCLUSIVE lock on its table, which blocks the table's writes until the migration
-- commits. Like 1202, a lock not granted within 2 s fails the migration (run it again).
SET LOCAL lock_timeout = '2s';

-- Coverage ---------------------------------------------------------------------------------------
--
-- PL/pgSQL and not SQL functions, so that a bulk delete plans each query once, and without a
-- `SET search_path` clause, which costs as much as the query it protects: instead every relation
-- is qualified with its schema, so no temporary table can stand in for one.

-- How long a lifted hold still protects from automatic deletion (R8).
CREATE FUNCTION rustdrive_release_grace() RETURNS interval
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$ SELECT interval '7 days' $$;

-- The tenant's rows here are a move's copy or leftovers: nothing to protect on this shard.
CREATE FUNCTION rustdrive_retention_exempt(p_tenant uuid) RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN EXISTS (SELECT 1 FROM public.tenant_residency
                   WHERE tenant_id = p_tenant AND state IN ('importing', 'departed'));
END
$$;

-- The three ways to be covered, each one query. They run for every node of a bulk delete, where
-- each query costs as much as the rest of the check, so cheaper questions come first: is any
-- user held (`rustdrive_users_held`), and does a hold name one who matters for this node
-- (`rustdrive_people_held`). Only then does it matter whether that hold still counts.

-- The node is a held target or below one.
CREATE FUNCTION rustdrive_place_held(
    p_tenant uuid, p_node uuid, p_path public.ltree, p_grace interval
) RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN EXISTS (
        SELECT 1 FROM public.legal_hold_targets t
        JOIN public.legal_holds h ON h.tenant_id = t.tenant_id AND h.id = t.hold_id
        WHERE t.tenant_id = p_tenant AND t.node_id IS NOT NULL
          AND replace(t.node_id::text, '-', '')
              = ANY (string_to_array(p_path::text, '.') || replace(p_node::text, '-', ''))
          AND (h.released_at IS NULL OR h.released_at > now() - p_grace)
    );
END
$$;

-- Some hold of the tenant, active or lifted, is on a user.
CREATE FUNCTION rustdrive_users_held(p_tenant uuid) RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN EXISTS (SELECT 1 FROM public.legal_hold_targets
                   WHERE tenant_id = p_tenant AND subject_id IS NOT NULL);
END
$$;

-- Some hold of the tenant, active or lifted, is on the owner of the node's personal drive or on
-- the creator of one of its versions.
CREATE FUNCTION rustdrive_people_held(p_tenant uuid, p_node uuid, p_drive uuid) RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN EXISTS (
        SELECT 1 FROM (
            SELECT owner_id AS subject_id FROM public.drives
            WHERE tenant_id = p_tenant AND id = p_drive AND kind = 'personal'
            UNION ALL
            SELECT created_by FROM public.versions WHERE tenant_id = p_tenant AND node_id = p_node
        ) people
        JOIN public.legal_hold_targets t
            ON t.tenant_id = p_tenant AND t.subject_id = people.subject_id
    );
END
$$;

-- The drive is the personal drive of a held user.
CREATE FUNCTION rustdrive_drive_owner_held(p_tenant uuid, p_drive uuid, p_grace interval)
RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN EXISTS (
        SELECT 1 FROM public.legal_hold_targets t
        JOIN public.drives d ON d.tenant_id = t.tenant_id AND d.owner_id = t.subject_id
        JOIN public.legal_holds h ON h.tenant_id = t.tenant_id AND h.id = t.hold_id
        WHERE t.tenant_id = p_tenant AND t.subject_id IS NOT NULL
          AND d.id = p_drive AND d.kind = 'personal'
          AND (h.released_at IS NULL OR h.released_at > now() - p_grace)
    );
END
$$;

CREATE FUNCTION rustdrive_creator_held(p_tenant uuid, p_subject text, p_grace interval)
RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN EXISTS (
        SELECT 1 FROM public.legal_hold_targets t
        JOIN public.legal_holds h ON h.tenant_id = t.tenant_id AND h.id = t.hold_id
        WHERE t.tenant_id = p_tenant AND t.subject_id = p_subject
          AND (h.released_at IS NULL OR h.released_at > now() - p_grace)
    );
END
$$;

-- One node with its versions, not what is below it. A quarantined upload is not covered until
-- its scan passes (R7).
CREATE FUNCTION rustdrive_node_preserved(
    p_tenant uuid, p_node uuid, p_drive uuid, p_path public.ltree, p_quarantined boolean,
    p_grace interval
) RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    IF p_quarantined THEN
        RETURN false;
    END IF;
    IF public.rustdrive_place_held(p_tenant, p_node, p_path, p_grace) THEN
        RETURN true;
    END IF;
    IF NOT public.rustdrive_users_held(p_tenant)
       OR NOT public.rustdrive_people_held(p_tenant, p_node, p_drive) THEN
        RETURN false;
    END IF;
    RETURN public.rustdrive_drive_owner_held(p_tenant, p_drive, p_grace) OR EXISTS (
        SELECT 1 FROM public.legal_hold_targets t
        JOIN public.legal_holds h ON h.tenant_id = t.tenant_id AND h.id = t.hold_id
        JOIN public.versions v ON v.tenant_id = t.tenant_id AND v.created_by = t.subject_id
        WHERE t.tenant_id = p_tenant AND t.subject_id IS NOT NULL AND v.node_id = p_node
          AND (h.released_at IS NULL OR h.released_at > now() - p_grace)
    );
END
$$;

-- A version of node `p_node` created by `p_creator`; false when the node does not exist (see
-- "Cascades" above).
CREATE FUNCTION rustdrive_version_preserved(
    p_tenant uuid, p_node uuid, p_creator text, p_grace interval
) RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
DECLARE
    v_node record;
BEGIN
    SELECT drive_id, path, quarantined INTO v_node
    FROM public.nodes WHERE tenant_id = p_tenant AND id = p_node;
    IF NOT FOUND OR v_node.quarantined THEN
        RETURN false;
    END IF;
    RETURN public.rustdrive_place_held(p_tenant, p_node, v_node.path, p_grace)
        OR (public.rustdrive_users_held(p_tenant)
            AND (public.rustdrive_creator_held(p_tenant, p_creator, p_grace)
                 OR public.rustdrive_drive_owner_held(p_tenant, v_node.drive_id, p_grace)));
END
$$;

-- Any version uses the blob and is preserved (R10: versions share a blob, and its key).
CREATE FUNCTION rustdrive_blob_preserved(p_tenant uuid, p_blob uuid, p_grace interval)
RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN EXISTS (
        SELECT 1 FROM public.versions v
        WHERE v.tenant_id = p_tenant AND v.blob_id = p_blob
          AND public.rustdrive_version_preserved(v.tenant_id, v.node_id, v.created_by, p_grace)
    );
END
$$;

-- `p_top` or anything below it is preserved: what deleting the subtree would meet, read from
-- the hold targets and not from every node below. (`SET search_path` for ltree's operators;
-- called once per request, never per row.)
CREATE FUNCTION rustdrive_subtree_preserved(p_tenant uuid, p_top uuid, p_grace interval)
RETURNS boolean
LANGUAGE plpgsql STABLE SET search_path = public, pg_temp AS $$
DECLARE
    v_top record;
BEGIN
    SELECT drive_id, path, quarantined INTO v_top
    FROM nodes WHERE tenant_id = p_tenant AND id = p_top;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    RETURN rustdrive_node_preserved(p_tenant, p_top, v_top.drive_id, v_top.path,
                                    v_top.quarantined, p_grace)
        OR EXISTS (
            SELECT 1 FROM legal_hold_targets t
            JOIN legal_holds h ON h.tenant_id = t.tenant_id AND h.id = t.hold_id
            JOIN nodes n ON n.tenant_id = t.tenant_id AND n.id = t.node_id
            WHERE t.tenant_id = p_tenant AND n.path <@ v_top.path AND NOT n.quarantined
              AND (h.released_at IS NULL OR h.released_at > now() - p_grace)
        )
        OR EXISTS (
            SELECT 1 FROM legal_hold_targets t
            JOIN legal_holds h ON h.tenant_id = t.tenant_id AND h.id = t.hold_id
            JOIN versions v ON v.tenant_id = t.tenant_id AND v.created_by = t.subject_id
            JOIN nodes n ON n.tenant_id = v.tenant_id AND n.id = v.node_id
            WHERE t.tenant_id = p_tenant AND n.path <@ v_top.path AND NOT n.quarantined
              AND (h.released_at IS NULL OR h.released_at > now() - p_grace)
        );
END
$$;

-- Anything of the tenant is preserved: none of its keys may be destroyed (R10).
CREATE FUNCTION rustdrive_tenant_preserved(p_tenant uuid, p_grace interval) RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN EXISTS (SELECT 1 FROM public.legal_holds
                   WHERE tenant_id = p_tenant
                     AND (released_at IS NULL OR released_at > now() - p_grace))
        OR EXISTS (SELECT 1 FROM public.tenant_retention
                   WHERE tenant_id = p_tenant AND has_retention);
END
$$;

-- Guards of the content ------------------------------------------------------------------------

-- Whether the tenant has an active hold or a minimum retention, so that a deletion must be
-- checked; holds its `tenant_retention` row FOR SHARE until the transaction ends. A missing row
-- says yes.
CREATE FUNCTION rustdrive_retention_in_use(p_tenant uuid) RETURNS boolean
LANGUAGE plpgsql AS $$
DECLARE
    v_in_use boolean;
BEGIN
    SELECT active_holds > 0 OR has_retention INTO v_in_use
    FROM public.tenant_retention WHERE tenant_id = p_tenant FOR SHARE;
    RETURN v_in_use IS NOT FALSE;
END
$$;

CREATE FUNCTION rustdrive_raise_retained() RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION USING
        ERRCODE = 'RD002',
        MESSAGE = 'retained',
        DETAIL = 'the content is kept by the tenant''s retention rules';
END
$$;

CREATE FUNCTION nodes_retention_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NOT public.rustdrive_retention_in_use(OLD.tenant_id) THEN
        RETURN OLD;
    END IF;
    IF public.rustdrive_node_preserved(OLD.tenant_id, OLD.id, OLD.drive_id, OLD.path,
                                       OLD.quarantined, interval '0')
       AND NOT public.rustdrive_retention_exempt(OLD.tenant_id) THEN
        PERFORM public.rustdrive_raise_retained();
    END IF;
    RETURN OLD;
END
$$;

-- The node first: in a cascade, the common case, it is gone and was judged.
CREATE FUNCTION versions_retention_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM public.nodes WHERE tenant_id = OLD.tenant_id AND id = OLD.node_id;
    IF NOT FOUND OR NOT public.rustdrive_retention_in_use(OLD.tenant_id) THEN
        RETURN OLD;
    END IF;
    IF public.rustdrive_version_preserved(OLD.tenant_id, OLD.node_id, OLD.created_by,
                                          interval '0')
       AND NOT public.rustdrive_retention_exempt(OLD.tenant_id) THEN
        PERFORM public.rustdrive_raise_retained();
    END IF;
    RETURN OLD;
END
$$;

-- A blob whose key-encryption key was destroyed before any hold is unreadable already: marking
-- it destroyed (an upload of the same content and the key rotation do) loses nothing.
CREATE FUNCTION blobs_retention_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NOT public.rustdrive_retention_in_use(OLD.tenant_id) THEN
        RETURN NEW;
    END IF;
    IF public.rustdrive_blob_preserved(OLD.tenant_id, OLD.id, interval '0')
       AND NOT public.rustdrive_retention_exempt(OLD.tenant_id)
       AND NOT EXISTS (SELECT 1 FROM public.tenant_keks k
                       WHERE k.tenant_id = OLD.tenant_id AND k.version = OLD.kek_version
                         AND k.state = 'destroyed') THEN
        PERFORM public.rustdrive_raise_retained();
    END IF;
    RETURN NEW;
END
$$;

CREATE FUNCTION tenant_keks_retention_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NOT public.rustdrive_retention_in_use(OLD.tenant_id) THEN
        RETURN NEW;
    END IF;
    IF public.rustdrive_tenant_preserved(OLD.tenant_id, interval '0')
       AND NOT public.rustdrive_retention_exempt(OLD.tenant_id) THEN
        PERFORM public.rustdrive_raise_retained();
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER nodes_retention BEFORE DELETE ON nodes
    FOR EACH ROW EXECUTE FUNCTION nodes_retention_guard();
CREATE TRIGGER versions_retention BEFORE DELETE ON versions
    FOR EACH ROW EXECUTE FUNCTION versions_retention_guard();
CREATE TRIGGER blobs_retention BEFORE UPDATE ON blobs
    FOR EACH ROW WHEN (OLD.wrapped_dek IS NOT NULL AND NEW.wrapped_dek IS NULL)
    EXECUTE FUNCTION blobs_retention_guard();
CREATE TRIGGER tenant_keks_retention BEFORE UPDATE ON tenant_keks
    FOR EACH ROW WHEN (OLD.state <> 'destroyed' AND NEW.state = 'destroyed')
    EXECUTE FUNCTION tenant_keks_retention_guard();

-- Guards of the hold tables --------------------------------------------------------------------

CREATE FUNCTION rustdrive_raise_hold_change(p_message text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = p_message;
END
$$;

-- `tenant_retention`: the hold count is recomputed on every write, so no statement can clear it
-- while a hold is active; `has_retention` never goes back; the row stays with its tenant.
CREATE FUNCTION tenant_retention_guard() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    IF TG_OP <> 'INSERT' AND rustdrive_retention_exempt(OLD.tenant_id) THEN
        RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
    END IF;
    IF TG_OP = 'DELETE' THEN
        PERFORM rustdrive_raise_hold_change('a tenant''s retention row is never deleted');
    END IF;
    IF TG_OP = 'INSERT' AND rustdrive_retention_exempt(NEW.tenant_id) THEN
        RETURN NEW;
    END IF;
    IF TG_OP = 'UPDATE' AND (NEW.tenant_id <> OLD.tenant_id
                             OR (OLD.has_retention AND NOT NEW.has_retention)) THEN
        PERFORM rustdrive_raise_hold_change('a tenant''s retention cannot be withdrawn');
    END IF;
    SELECT count(*) INTO NEW.active_holds
    FROM legal_holds WHERE tenant_id = NEW.tenant_id AND released_at IS NULL;
    RETURN NEW;
END
$$;

CREATE TRIGGER tenant_retention_guard BEFORE INSERT OR UPDATE OR DELETE ON tenant_retention
    FOR EACH ROW EXECUTE FUNCTION tenant_retention_guard();

-- The tenant's `tenant_retention` row, created when missing, locked until the transaction ends.
CREATE FUNCTION rustdrive_lock_retention(p_tenant uuid) RETURNS void
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    PERFORM 1 FROM tenant_retention WHERE tenant_id = p_tenant FOR UPDATE;
    IF NOT FOUND THEN
        INSERT INTO tenant_retention (tenant_id) VALUES (p_tenant)
        ON CONFLICT (tenant_id) DO NOTHING;
        PERFORM 1 FROM tenant_retention WHERE tenant_id = p_tenant FOR UPDATE;
    END IF;
END
$$;

-- `legal_holds`: a hold starts active; its only change is being lifted, once, at the database's
-- time; it is never deleted.
CREATE FUNCTION legal_holds_guard() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
DECLARE
    v_kept legal_holds%ROWTYPE;
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF NOT rustdrive_retention_exempt(OLD.tenant_id) THEN
            PERFORM rustdrive_raise_hold_change('a legal hold is never deleted');
        END IF;
        RETURN OLD;
    END IF;
    IF TG_OP = 'INSERT' THEN
        IF NOT rustdrive_retention_exempt(NEW.tenant_id) THEN
            PERFORM rustdrive_lock_retention(NEW.tenant_id);
            IF NEW.released_at IS NOT NULL THEN
                PERFORM rustdrive_raise_hold_change('a legal hold starts active');
            END IF;
        END IF;
        RETURN NEW;
    END IF;
    IF rustdrive_retention_exempt(OLD.tenant_id) THEN
        RETURN NEW;
    END IF;
    PERFORM rustdrive_lock_retention(OLD.tenant_id);
    v_kept := NEW;
    v_kept.released_by := OLD.released_by;
    v_kept.released_at := OLD.released_at;
    v_kept.release_reason := OLD.release_reason;
    IF v_kept IS DISTINCT FROM OLD OR OLD.released_at IS NOT NULL OR NEW.released_at IS NULL THEN
        PERFORM rustdrive_raise_hold_change('a legal hold changes only by being lifted once');
    END IF;
    NEW.released_at := now();
    RETURN NEW;
END
$$;

CREATE TRIGGER legal_holds_guard BEFORE INSERT OR UPDATE OR DELETE ON legal_holds
    FOR EACH ROW EXECUTE FUNCTION legal_holds_guard();

-- The count follows the holds: any write of the row recomputes it.
CREATE FUNCTION legal_holds_count() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    IF NOT rustdrive_retention_exempt(NEW.tenant_id) THEN
        UPDATE tenant_retention SET updated_at = now() WHERE tenant_id = NEW.tenant_id;
    END IF;
    RETURN NULL;
END
$$;

CREATE TRIGGER legal_holds_count AFTER INSERT OR UPDATE ON legal_holds
    FOR EACH ROW EXECUTE FUNCTION legal_holds_count();

-- `legal_hold_targets`: targets are only added. A person adds them to an active hold, under the
-- same lock as placing it. A move derives them for a node leaving a held folder, also for a hold
-- in its release grace, under the FOR SHARE lock the move already has: the node's own row lock
-- orders it with deletions, and two moves upgrading their lock would deadlock.
CREATE FUNCTION legal_hold_targets_guard() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
DECLARE
    v_grace interval := interval '0';
BEGIN
    IF TG_OP <> 'INSERT' THEN
        IF NOT rustdrive_retention_exempt(OLD.tenant_id) THEN
            PERFORM rustdrive_raise_hold_change('a legal hold''s targets are only added');
        END IF;
        RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
    END IF;
    IF rustdrive_retention_exempt(NEW.tenant_id) THEN
        RETURN NEW;
    END IF;
    IF NEW.derived THEN
        PERFORM 1 FROM tenant_retention WHERE tenant_id = NEW.tenant_id FOR SHARE;
        v_grace := rustdrive_release_grace();
    ELSE
        PERFORM rustdrive_lock_retention(NEW.tenant_id);
    END IF;
    IF EXISTS (SELECT 1 FROM legal_holds
               WHERE tenant_id = NEW.tenant_id AND id = NEW.hold_id
                 AND released_at <= now() - v_grace) THEN
        PERFORM rustdrive_raise_hold_change('a lifted legal hold takes no targets');
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER legal_hold_targets_guard BEFORE INSERT OR UPDATE OR DELETE ON legal_hold_targets
    FOR EACH ROW EXECUTE FUNCTION legal_hold_targets_guard();
