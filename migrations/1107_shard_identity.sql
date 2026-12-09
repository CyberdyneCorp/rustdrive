-- Phase 8 (tenant sharding, decision T13): which shard of which installation this database is.
--
-- `schema_meta` (0001) gains two keys, written once by `rustdrive admin shard add` and
-- `rustdrive admin catalog init` through `rustdrive_claim_shard_identity`:
--
--   shard_id         the shard's ID (`^[a-z][a-z0-9]{0,15}$`)
--   installation_id  the installation's ID, the catalog's `catalog_meta.installation_id`
--
-- Each shard pool reads them at connect (`rustdrive_shard_identity`) and compares them with
-- its configuration; a mismatch keeps the shard unavailable and never routed to, so a URL that
-- points at another shard's database cannot serve that shard's tenants.
--
-- A claim is idempotent for the same identity and refused (SQLSTATE RD002) for another: a
-- database belongs to one shard of one installation for its lifetime. A database migrated
-- before phase 8 has no identity until it is claimed.
--
-- Duration: function definitions only; milliseconds.
CREATE FUNCTION rustdrive_shard_identity(OUT shard_id text, OUT installation_id uuid)
LANGUAGE sql STABLE SET search_path = public, pg_temp AS $$
    SELECT
        (SELECT value FROM schema_meta WHERE key = 'shard_id'),
        (SELECT value::uuid FROM schema_meta WHERE key = 'installation_id')
$$;

CREATE FUNCTION rustdrive_claim_shard_identity(p_shard text, p_installation uuid)
RETURNS void
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
DECLARE
    current_shard text;
    current_installation uuid;
BEGIN
    IF p_shard IS NULL OR p_shard !~ '^[a-z][a-z0-9]{0,15}$' THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid shard ID';
    END IF;
    IF p_installation IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid installation ID';
    END IF;
    -- Two concurrent claims of one empty database: the second waits, then sees the first.
    LOCK TABLE schema_meta IN SHARE ROW EXCLUSIVE MODE;
    SELECT i.shard_id, i.installation_id INTO current_shard, current_installation
    FROM rustdrive_shard_identity() i;
    IF current_shard IS NULL AND current_installation IS NULL THEN
        INSERT INTO schema_meta (key, value) VALUES
            ('shard_id', p_shard),
            ('installation_id', p_installation::text);
        RETURN;
    END IF;
    IF current_shard IS DISTINCT FROM p_shard
       OR current_installation IS DISTINCT FROM p_installation THEN
        RAISE EXCEPTION USING
            ERRCODE = 'RD002',
            MESSAGE = 'shard_identity_mismatch',
            DETAIL = format('this database is shard %s of installation %s',
                            current_shard, current_installation);
    END IF;
END
$$;
