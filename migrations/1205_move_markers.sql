-- Phase 9 (online tenant move, decision L8): the final position of an online move.
--
-- Under the fence, after the drain, the mover inserts the move's next marker row here and calls
-- `pg_logical_emit_message(true, 'rustdrive.move', '<move id>')` in one source transaction,
-- then waits until the destination's replication origin reaches the message's position: then
-- everything the tenant wrote before the fence has been applied. The row is what makes the
-- transaction reach the subscription (a transaction holding only the message is empty for it,
-- `postgres/tests/logical_facts.rs`). `seq` counts the move's fence attempts.
--
-- Each move's publication includes this table with the tenant's filter; it is not in the copy
-- manifest and is not verified. The teardown deletes the move's rows on both sides.
--
-- Duration: a new, empty table and a function replaced; milliseconds.
CREATE TABLE move_markers (
    move_id    uuid NOT NULL,
    tenant_id  uuid NOT NULL,
    seq        integer NOT NULL CHECK (seq >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, move_id, seq)
);

-- 1204's grants, plus this table: the replication role reads every published table.
CREATE OR REPLACE FUNCTION rustdrive_grant_replication(p_role name DEFAULT 'rustdrive_replication')
RETURNS integer
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
DECLARE
    v_table  text;
    v_tables integer := 0;
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = p_role) THEN
        RETURN 0;
    END IF;
    EXECUTE format('GRANT USAGE ON SCHEMA public TO %I', p_role);
    FOR v_table IN
        SELECT DISTINCT c.relname
        FROM pg_trigger t
        JOIN pg_class c ON c.oid = t.tgrelid
        WHERE t.tgname = 'rustdrive_move_track_applied'
          AND c.relnamespace = 'public'::regnamespace
        UNION
        SELECT 'move_markers'
    LOOP
        EXECUTE format('GRANT SELECT ON TABLE %I TO %I', v_table, p_role);
        v_tables := v_tables + 1;
    END LOOP;
    RETURN v_tables;
END
$$;

SELECT rustdrive_grant_replication();
