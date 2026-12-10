-- Phase 8 (tenant sharding, decisions T16 and T17): helpers of the tenant mover
-- (`crates/adapters/postgres/src/moves/`).
--
-- `rustdrive_move_checksum(table, key, columns, tenant)`: the verification of a move compares,
-- per table, the tenant's row count and an order-independent digest of its rows on both
-- shards. Each row's text (`ROW(columns)::text`, columns as the caller names them) is hashed
-- with SHA-256, and the first 128 bits of every hash are summed as two 64-bit halves, so the
-- digest does not depend on row order and needs no sort. The text formats of time, intervals,
-- floats and bytea depend on settings, so the function pins them: two shards configured
-- differently still produce the same text. It runs with the caller's rights (the caller must
-- be allowed to read the table). The digest detects lost, extra and altered rows; it is an
-- integrity check, not a defence against someone who can write both databases.
--
-- `rustdrive_advance_sequence(table, column, at_least)`: after a copy the destination's
-- sequences (`events.seq`, the `credit_ledger` identity) must exceed every copied value (T9),
-- or the moved tenant's next number would collide with one it brought along. The API role may
-- use sequences but not set them, so this definer function advances the column's sequence to
-- `at_least` and never moves it backwards. It serves only the two columns a move advances,
-- `events.seq` and `credit_ledger.id` (tables the API role may already lock and write), and
-- refuses (42501) any other: no other table is locked or sequence set with the owner's rights.
-- `at_least` is capped at 2^62, so even a hostile caller leaves 2^62 numbers to draw. It locks
-- the table in SHARE mode first: inserts in flight finish and new ones wait, so no number drawn
-- between the read and the `setval` can be handed out twice. The lock lasts milliseconds,
-- under a 10 s `lock_timeout`.
--
-- Duration: function definitions only; milliseconds.
CREATE FUNCTION rustdrive_move_checksum(
    p_table regclass,
    p_key text,
    p_columns text[],
    p_tenant uuid,
    OUT row_count bigint,
    OUT digest text
)
LANGUAGE plpgsql STABLE
SET search_path = public, pg_temp
SET TimeZone = 'UTC'
SET DateStyle = 'ISO, YMD'
SET IntervalStyle = 'postgres'
SET extra_float_digits = 1
SET bytea_output = 'hex'
AS $$
DECLARE
    columns text;
BEGIN
    IF p_columns IS NULL OR cardinality(p_columns) = 0 THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'no columns to checksum';
    END IF;
    SELECT string_agg(format('%I', c), ', ' ORDER BY o) INTO columns
    FROM unnest(p_columns) WITH ORDINALITY AS u(c, o);
    EXECUTE format(
        $q$SELECT count(*),
                  encode(sha256(convert_to(
                      coalesce(sum(('x' || substr(h, 1, 16))::bit(64)::bigint::numeric), 0)::text
                      || ':' ||
                      coalesce(sum(('x' || substr(h, 17, 16))::bit(64)::bigint::numeric), 0)::text,
                      'UTF8')), 'hex')
           FROM (SELECT encode(sha256(convert_to(ROW(%s)::text, 'UTF8')), 'hex') AS h
                 FROM %s WHERE %I = $1) AS r$q$,
        columns, p_table, p_key)
    INTO row_count, digest
    USING p_tenant;
END
$$;

CREATE FUNCTION rustdrive_advance_sequence(p_table regclass, p_column text, p_at_least bigint)
RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = public, pg_temp
SET lock_timeout = '10s'
AS $$
DECLARE
    seq regclass;
    current bigint;
BEGIN
    IF (p_table, p_column) NOT IN (('public.events'::regclass, 'seq'),
                                   ('public.credit_ledger'::regclass, 'id')) THEN
        RAISE EXCEPTION USING
            ERRCODE = '42501',
            MESSAGE = format('a move does not advance %s.%s', p_table, p_column);
    END IF;
    IF p_at_least IS NULL OR p_at_least < 0 OR p_at_least > 4611686018427387904 THEN
        RAISE EXCEPTION USING
            ERRCODE = '22023',
            MESSAGE = format('cannot advance a sequence to %s', p_at_least);
    END IF;
    seq := pg_get_serial_sequence(p_table::text, p_column)::regclass;
    EXECUTE format('LOCK TABLE %s IN SHARE MODE', p_table);
    current := coalesce(pg_sequence_last_value(seq), 0);
    IF p_at_least > current THEN
        PERFORM setval(seq, p_at_least, true);
        RETURN p_at_least;
    END IF;
    RETURN current;
END
$$;

REVOKE ALL ON FUNCTION rustdrive_advance_sequence(regclass, text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION rustdrive_advance_sequence(regclass, text, bigint) TO rustdrive_api;
