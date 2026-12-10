-- Phase 9 (online tenant move, decisions L8 and L15): the rows an online move applied on the
-- destination since verification pass 1 began.
--
-- Pass 2, under the fence, compares only these rows with the source, so its cost follows the
-- tenant's changes since pass 1, not its size. `rustdrive_move_track_applied` is a replica-only
-- row trigger (`ENABLE REPLICA`: it fires in the subscription's workers and never in an API or
-- worker session) on every table a move publishes, the manifest's copied tables. It records the
-- primary key of each applied row, with the last operation, while the tenant's destination row
-- in `move_replication` (1200) has `tracking`; the initial copy runs before tracking is set and
-- logs nothing.
--
-- The table is UNLOGGED: a crash of the destination empties it, which pass 2 cannot notice, but
-- pass 3 (a full checksum after cut-over) still does. The teardown deletes a move's rows.
--
-- Trigger arguments: the tenant column (`id` in `tenants`, `tenant_id` elsewhere), then the
-- primary-key columns, read here from the catalog. A migration that changes a published
-- table's primary key, or adds a published table, recreates or adds the trigger
-- (`online_schema.rs` checks that the triggered tables are the manifest's copied tables).
--
-- Duration: a new table, a function and one trigger per published table (56). Each
-- `CREATE TRIGGER` and `ENABLE REPLICA TRIGGER` takes a SHARE ROW EXCLUSIVE lock on its table,
-- which blocks the table's writes until the migration commits. A lock not granted within 2 s
-- fails the migration (run it again); the locks are taken one table after the other, so in the
-- worst case, each lock waiting almost 2 s, the tables locked first see their writes wait
-- about 2 minutes before the migration fails and releases them.
SET LOCAL lock_timeout = '2s';

CREATE UNLOGGED TABLE move_applied_keys (
    move_id    uuid NOT NULL,
    table_name text NOT NULL,
    pk         jsonb NOT NULL,
    op         text NOT NULL CHECK (op IN ('insert', 'update', 'delete')),
    applied_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (move_id, table_name, pk)
);

CREATE FUNCTION rustdrive_move_track_applied() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
DECLARE
    v_row  jsonb;
    v_move uuid;
    v_key  jsonb := '{}'::jsonb;
BEGIN
    IF TG_OP = 'DELETE' THEN
        v_row := to_jsonb(OLD);
    ELSE
        v_row := to_jsonb(NEW);
    END IF;
    SELECT move_id INTO v_move
    FROM move_replication
    WHERE tenant_id = (v_row ->> TG_ARGV[0])::uuid AND role = 'destination' AND tracking;
    IF v_move IS NULL THEN
        RETURN NULL;
    END IF;
    FOR i IN 1 .. TG_NARGS - 1 LOOP
        v_key := v_key || jsonb_build_object(TG_ARGV[i], v_row -> TG_ARGV[i]);
    END LOOP;
    INSERT INTO move_applied_keys (move_id, table_name, pk, op)
    VALUES (v_move, TG_TABLE_NAME, v_key, lower(TG_OP))
    ON CONFLICT (move_id, table_name, pk)
    DO UPDATE SET op = EXCLUDED.op, applied_at = EXCLUDED.applied_at;
    RETURN NULL;
END
$$;

DO $$
DECLARE
    v_table   text;
    v_columns text;
BEGIN
    FOREACH v_table IN ARRAY ARRAY[
        'tenants', 'tenant_keks', 'key_rotations', 'tenant_users', 'tenant_credits',
        'credit_ledger', 'tenant_egress', 'groups', 'group_members', 'blobs', 'drives', 'nodes',
        'versions', 'drive_members', 'node_stars', 'permissions', 'share_index', 'share_links',
        'file_requests', 'file_request_uploads', 'metadata_schemas', 'metadata', 'labels',
        'node_labels', 'annotations', 'comments', 'comment_mentions', 'access_keys',
        'bucket_aliases', 'dav_locks', 's3_multipart_uploads', 's3_multipart_parts',
        's3_multipart_orphans', 'uploads', 'jobs', 'idempotency_keys', 'events',
        'webhook_subscriptions', 'webhook_deliveries', 'webhook_attempts', 'hook_components',
        'hook_bindings', 'hook_runs', 'ipfs_pins', 'ipfs_remote_pinning', 'arweave_archives',
        'confirmation_tokens', 'sites', 'site_snapshots', 'site_snapshot_files',
        'rebac_backfill_progress', 'audit_log', 'audit_checkpoints', 'audit_anchoring',
        'audit_anchors', 'audit_verify_progress'
    ] LOOP
        SELECT string_agg(quote_literal(a.attname), ', ' ORDER BY k.ord)
        INTO v_columns
        FROM pg_index i
        CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k (attnum, ord)
        JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
        WHERE i.indrelid = format('public.%I', v_table)::regclass AND i.indisprimary;
        IF v_columns IS NULL THEN
            RAISE EXCEPTION 'published table % has no primary key', v_table;
        END IF;
        EXECUTE format(
            'CREATE TRIGGER rustdrive_move_track_applied AFTER INSERT OR UPDATE OR DELETE ON %I '
            'FOR EACH ROW EXECUTE FUNCTION rustdrive_move_track_applied(%L, %s)',
            v_table, CASE WHEN v_table = 'tenants' THEN 'id' ELSE 'tenant_id' END, v_columns);
        EXECUTE format(
            'ALTER TABLE %I ENABLE REPLICA TRIGGER rustdrive_move_track_applied', v_table);
    END LOOP;
END
$$;
