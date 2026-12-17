-- Retention and legal hold (change `retention-legal-hold-worm`, decisions R2, R3, R5, R7):
-- what a tenant keeps, for how long, and what may not be deleted at all.
--
--   tenant_retention     one row per tenant, the row every deletion reads first: how many
--                        holds are active and whether any content is under a minimum retention.
--                        Both zero lets the triggers of 1401 return at once. It is also the
--                        lock that orders deletions and holds: a deletion, a shred or a move
--                        takes it FOR SHARE, placing or lifting a hold FOR UPDATE.
--   retention_policies   the policy of a scope (the tenant with `node_id` NULL, else a folder;
--                        a drive's is its root folder's) as revisions. The one in force is the
--                        highest revision not cancelled whose `effective_at` has come; a change
--                        that could delete sooner waits there for its `effective_at`.
--   legal_holds          a named hold with its reason; lifted once, never deleted.
--   legal_hold_targets   what a hold is on: a file, a folder or a drive (its root folder) with
--                        everything below, or a user (their personal drive and every version
--                        they created). `derived` targets are nodes that were moved out of a
--                        held folder.
--
-- A target has no foreign key to its node: the record of a lifted hold outlives the content it
-- was on.
--
-- All four are tenant rows on the tenant's shard: the move manifest copies them (rule `Copy`,
-- purge `Rows`), so an online move publishes them and gets 1202's tracking trigger on each, and
-- the replication role may read them (1204).
--
-- Every existing tenant gets its `tenant_retention` row here and every later one by trigger,
-- whichever release creates it. No policy and no hold is created: an upgrade changes nothing.
--
-- Duration: four new tables, a row per tenant; milliseconds to seconds. The foreign keys and the
-- trigger take a SHARE ROW EXCLUSIVE lock on `tenants` and `nodes`, which blocks their writes
-- until the migration commits; a lock not granted within 10 s fails it (run it again).
SET LOCAL lock_timeout = '10s';

CREATE TABLE tenant_retention (
    tenant_id     uuid PRIMARY KEY REFERENCES tenants (id),
    -- Holds not lifted. Derived: 1401's trigger recomputes it on every change of the row.
    active_holds  bigint NOT NULL DEFAULT 0 CHECK (active_holds >= 0),
    -- Some version of the tenant is, or was, under a minimum retention.
    has_retention boolean NOT NULL DEFAULT false,
    updated_at    timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE retention_policies (
    tenant_id         uuid NOT NULL REFERENCES tenants (id),
    id                uuid NOT NULL,
    -- NULL: the tenant's policy.
    node_id           uuid,
    -- 1, 2, ... per scope.
    revision          integer NOT NULL CHECK (revision >= 1),
    -- Each rule may be unset (inherited from the next scope up).
    trash_days        integer CHECK (trash_days BETWEEN 1 AND 3650),
    trash_forever     boolean NOT NULL DEFAULT false,
    version_keep_last integer CHECK (version_keep_last >= 1),
    version_keep_days integer CHECK (version_keep_days BETWEEN 1 AND 36500),
    effective_at      timestamptz NOT NULL,
    created_by        text NOT NULL,
    created_at        timestamptz NOT NULL DEFAULT now(),
    -- A revision cancelled, or replaced by a newer one, before it took effect.
    cancelled_by      text,
    cancelled_at      timestamptz,
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE,
    UNIQUE NULLS NOT DISTINCT (tenant_id, node_id, revision),
    CHECK (NOT trash_forever OR trash_days IS NULL),
    CHECK (effective_at >= created_at),
    CHECK ((cancelled_at IS NULL) = (cancelled_by IS NULL))
);

CREATE TABLE legal_holds (
    tenant_id      uuid NOT NULL REFERENCES tenants (id),
    id             uuid NOT NULL,
    name           text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    reason         text NOT NULL CHECK (char_length(reason) BETWEEN 1 AND 2000),
    placed_by      text NOT NULL,
    placed_at      timestamptz NOT NULL DEFAULT now(),
    released_by    text,
    released_at    timestamptz,
    release_reason text CHECK (char_length(release_reason) BETWEEN 1 AND 2000),
    PRIMARY KEY (tenant_id, id),
    CHECK ((released_at IS NULL) = (released_by IS NULL)),
    CHECK ((released_at IS NULL) = (release_reason IS NULL))
);

CREATE INDEX legal_holds_active ON legal_holds (tenant_id) WHERE released_at IS NULL;

CREATE TABLE legal_hold_targets (
    tenant_id  uuid NOT NULL,
    id         uuid NOT NULL DEFAULT gen_random_uuid(),
    hold_id    uuid NOT NULL,
    kind       text NOT NULL CHECK (kind IN ('file', 'folder', 'drive', 'user')),
    node_id    uuid,
    subject_id text CHECK (length(subject_id) >= 1),
    derived    boolean NOT NULL DEFAULT false,
    -- NULL: derived by a system action.
    added_by   text,
    added_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, hold_id) REFERENCES legal_holds (tenant_id, id),
    CHECK ((kind = 'user') = (subject_id IS NOT NULL)),
    CHECK ((kind = 'user') = (node_id IS NULL)),
    CHECK (NOT derived OR kind IN ('file', 'folder')),
    CHECK (derived OR added_by IS NOT NULL)
);

CREATE UNIQUE INDEX legal_hold_targets_node ON legal_hold_targets (tenant_id, hold_id, node_id)
    WHERE node_id IS NOT NULL;
CREATE UNIQUE INDEX legal_hold_targets_user ON legal_hold_targets (tenant_id, hold_id, subject_id)
    WHERE subject_id IS NOT NULL;
-- Coverage looks targets up by the labels of a node's path (its ancestors' IDs, hex without
-- dashes) and by user.
CREATE INDEX legal_hold_targets_by_label
    ON legal_hold_targets (tenant_id, (replace(node_id::text, '-', ''))) WHERE node_id IS NOT NULL;
CREATE INDEX legal_hold_targets_by_subject
    ON legal_hold_targets (tenant_id, subject_id) WHERE subject_id IS NOT NULL;

-- A tenant created from now on, by this release or the previous one, gets its row in the same
-- transaction; a move's copy replaces it with the source's.
CREATE FUNCTION tenant_retention_on_create() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    INSERT INTO tenant_retention (tenant_id) VALUES (NEW.id) ON CONFLICT (tenant_id) DO NOTHING;
    RETURN NULL;
END
$$;

-- Before the backfill: its lock on `tenants` lets no tenant slip between the two.
CREATE TRIGGER tenants_retention AFTER INSERT ON tenants
    FOR EACH ROW EXECUTE FUNCTION tenant_retention_on_create();

INSERT INTO tenant_retention (tenant_id)
SELECT id FROM tenants
ON CONFLICT (tenant_id) DO NOTHING;

-- 1202's tracking trigger on the new published tables (their primary keys, tenant first).
DO $$
DECLARE
    v_table   text;
    v_columns text;
BEGIN
    FOREACH v_table IN ARRAY ARRAY[
        'tenant_retention', 'retention_policies', 'legal_holds', 'legal_hold_targets'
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
