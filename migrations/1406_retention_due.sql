-- Retention policies at work (change `retention-legal-hold-worm`, decisions R2 to R4): what the
-- policies of 1400 make due, for the `trash.purge` and `versions.prune` singletons and for the
-- preview of a policy change, so that a preview counts what the jobs would delete.
--
--   rustdrive_effective_rules   the rules a place follows: rule by rule the nearest policy above
--                               it that sets the rule, then the tenant's
--   rustdrive_trash_expired     a trashed item has stayed its period in the trash
--   rustdrive_due_versions      the versions of a file its rules no longer keep
--
-- They take the moment they judge, so the caller's clock decides what is in force and how old
-- something is; the caller has compared that clock with the database's (R17). Days are 24 hours,
-- whatever the session's time zone. Whether content is preserved is asked of the functions of
-- 1401, on the database's clock.
--
-- `confirmation_tokens` takes the action a policy change is confirmed with (R3): the CHECK of
-- 0902 is replaced, which reads the table's few rows.
--
-- Without a policy nothing changes: an item expires after the installation's period and no
-- version is due.
--
-- Duration: function definitions and one small table's constraint; milliseconds. A lock on
-- `confirmation_tokens` not granted within 10 s fails the migration (run it again).
SET LOCAL lock_timeout = '10s';

ALTER TABLE confirmation_tokens DROP CONSTRAINT confirmation_tokens_action_check;
ALTER TABLE confirmation_tokens ADD CONSTRAINT confirmation_tokens_action_check
    CHECK (action IN ('arweave.archive', 'site.publish', 'retention.policy'));

-- PL/pgSQL with every relation qualified and no `SET search_path`, as in 1401: they run once per
-- row of a job's scan.

-- `p_path` is the place's own path (its ancestors' IDs, hex without dashes, itself last). A rule
-- nobody sets is NULL; `trash_days` 0 means forever.
CREATE FUNCTION rustdrive_effective_rules(
    p_tenant uuid, p_path public.ltree, p_at timestamptz,
    OUT trash_days integer, OUT version_keep_last integer, OUT version_keep_days integer
)
LANGUAGE plpgsql STABLE AS $$
BEGIN
    SELECT (array_agg(r.days ORDER BY r.depth DESC) FILTER (WHERE r.days IS NOT NULL))[1],
           (array_agg(r.keep_last ORDER BY r.depth DESC)
               FILTER (WHERE r.keep_last IS NOT NULL))[1],
           (array_agg(r.keep_days ORDER BY r.depth DESC)
               FILTER (WHERE r.keep_days IS NOT NULL))[1]
    INTO trash_days, version_keep_last, version_keep_days
    FROM (
        -- The revision in force of each scope on the way: the latest whose time has come.
        SELECT DISTINCT ON (s.depth)
               s.depth, s.days, s.keep_last, s.keep_days
        FROM (
            SELECT 0::bigint AS depth, p.revision,
                   CASE WHEN p.trash_forever THEN 0 ELSE p.trash_days END AS days,
                   p.version_keep_last AS keep_last, p.version_keep_days AS keep_days
            FROM public.retention_policies p
            WHERE p.tenant_id = p_tenant AND p.node_id IS NULL
              AND p.cancelled_at IS NULL AND p.effective_at <= p_at
            UNION ALL
            SELECT l.depth, p.revision,
                   CASE WHEN p.trash_forever THEN 0 ELSE p.trash_days END,
                   p.version_keep_last, p.version_keep_days
            FROM unnest(string_to_array(p_path::text, '.')) WITH ORDINALITY AS l (label, depth)
            JOIN public.retention_policies p
              ON p.tenant_id = p_tenant AND p.node_id = l.label::uuid
            WHERE p.cancelled_at IS NULL AND p.effective_at <= p_at
        ) s
        ORDER BY s.depth, s.revision DESC
    ) r;
END
$$;

-- Whether trash item `p_node` (a trash root with path `p_path`), trashed at `p_trashed_at`, may
-- go at `p_at`. An item is deleted with everything trashed with it, so it stays until its own
-- period and that of every folder inside it with a trash rule of its own have passed.
-- `p_default_secs` is the installation's period.
CREATE FUNCTION rustdrive_trash_expired(
    p_tenant uuid, p_node uuid, p_path public.ltree, p_trashed_at timestamptz, p_at timestamptz,
    p_default_secs double precision
) RETURNS boolean
LANGUAGE plpgsql STABLE AS $$
DECLARE
    v_default timestamptz := p_at - make_interval(secs => p_default_secs);
    v_days    integer;
BEGIN
    IF NOT EXISTS (SELECT 1 FROM public.retention_policies
                   WHERE tenant_id = p_tenant AND cancelled_at IS NULL AND effective_at <= p_at)
    THEN
        RETURN p_trashed_at < v_default;
    END IF;
    SELECT r.trash_days INTO v_days
    FROM public.rustdrive_effective_rules(p_tenant, p_path, p_at) r;
    IF v_days = 0 OR p_trashed_at >= coalesce(
        p_at - make_interval(secs => v_days * 86400::double precision), v_default)
    THEN
        RETURN false;
    END IF;
    RETURN NOT EXISTS (
        SELECT 1 FROM (
            SELECT DISTINCT ON (p.node_id) p.node_id, p.trash_days, p.trash_forever
            FROM public.retention_policies p
            WHERE p.tenant_id = p_tenant AND p.node_id IS NOT NULL
              AND p.cancelled_at IS NULL AND p.effective_at <= p_at
            ORDER BY p.node_id, p.revision DESC
        ) inside
        JOIN public.nodes n ON n.tenant_id = p_tenant AND n.id = inside.node_id
        WHERE n.trash_root_id = p_node
          AND (inside.trash_forever OR p_trashed_at >= p_at
               - make_interval(secs => inside.trash_days * 86400::double precision))
    );
END
$$;

-- The versions of file `p_node` that every version rule it follows lets go at `p_at`, oldest
-- first: not among the newest `version_keep_last`, and replaced (the next version created) more
-- than `version_keep_days` ago. None without a version rule, for a trashed or quarantined file,
-- and never the current version or one kept forever. With `p_unpreserved` those a hold keeps
-- from automatic deletion are left out; without it (a preview) they count, so the figures do not
-- give a hold away.
CREATE FUNCTION rustdrive_due_versions(
    p_tenant uuid, p_node uuid, p_at timestamptz, p_unpreserved boolean
) RETURNS SETOF uuid
LANGUAGE plpgsql STABLE AS $$
DECLARE
    v_file  record;
    v_rules record;
    v_held  boolean;
BEGIN
    SELECT path, current_version_id INTO v_file
    FROM public.nodes
    WHERE tenant_id = p_tenant AND id = p_node AND kind = 'file'
      AND trashed_at IS NULL AND NOT quarantined;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    SELECT * INTO v_rules FROM public.rustdrive_effective_rules(p_tenant, v_file.path, p_at);
    IF v_rules.version_keep_last IS NULL AND v_rules.version_keep_days IS NULL THEN
        RETURN;
    END IF;
    v_held := p_unpreserved AND public.rustdrive_tenant_preserved(
        p_tenant, public.rustdrive_release_grace());
    RETURN QUERY
        SELECT d.id
        FROM (
            SELECT v.id, v.number, v.keep_forever, v.created_by,
                   row_number() OVER newest AS place,
                   lag(v.created_at) OVER newest AS replaced_at
            FROM public.versions v
            WHERE v.tenant_id = p_tenant AND v.node_id = p_node
            WINDOW newest AS (ORDER BY v.number DESC)
        ) d
        WHERE d.place > coalesce(v_rules.version_keep_last, 1)
          AND (v_rules.version_keep_days IS NULL
               OR d.replaced_at < p_at - make_interval(
                   secs => v_rules.version_keep_days * 86400::double precision))
          AND NOT d.keep_forever
          AND d.id IS DISTINCT FROM v_file.current_version_id
          AND NOT (v_held AND public.rustdrive_version_preserved(
              p_tenant, p_node, d.created_by, public.rustdrive_release_grace()))
        ORDER BY d.number;
END
$$;
