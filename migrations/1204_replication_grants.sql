-- Phase 9 (online tenant move, decision L12): what the replication role may read.
--
-- An online move's subscription connects to the source as `rustdrive_replication`, a role the
-- operator creates on every shard server (`LOGIN REPLICATION`, nothing else, no `BYPASSRLS`).
-- Its table-sync workers read the published tables, so the role needs `SELECT` on them and on
-- nothing else: the tables carrying 1202's tracking trigger (the manifest's copied tables) and,
-- from 1205, `move_markers`.
--
-- `rustdrive_grant_replication(role)` grants exactly that and returns the number of tables
-- granted; it grants nothing and returns 0 when the role does not exist. This migration calls
-- it for `rustdrive_replication`; an operator who creates the role later runs
-- `SELECT rustdrive_grant_replication();` as the schema owner (the probe of
-- `rustdrive admin shard check-replication` names missing grants).
--
-- Duration: grants only; milliseconds.
CREATE FUNCTION rustdrive_grant_replication(p_role name DEFAULT 'rustdrive_replication')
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
    LOOP
        EXECUTE format('GRANT SELECT ON TABLE %I TO %I', v_table, p_role);
        v_tables := v_tables + 1;
    END LOOP;
    RETURN v_tables;
END
$$;

REVOKE ALL ON FUNCTION rustdrive_grant_replication(name) FROM PUBLIC;

SELECT rustdrive_grant_replication();
