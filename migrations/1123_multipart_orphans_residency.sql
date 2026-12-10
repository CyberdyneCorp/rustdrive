-- Phase 8 (tenant sharding, decisions T5 and T18): a deleted multipart part of a tenant this
-- shard does not own records no orphan.
--
-- 0730's trigger records every deleted or replaced part's staging key in
-- `s3_multipart_orphans`, and the `s3.multipart_expiry` singleton later deletes the object.
-- Two deletions are not the tenant's own: the departed purge removing a moved tenant's rows
-- from its old shard, and a move clearing its partial copy on the destination (`importing`).
-- The staged objects belong to the copy that lives on, on the other shard, so recording them
-- here would let a sweep delete objects in use. The invariant (T5): objects are deleted only
-- by the shard where the tenant is `active`.
--
-- Duration: a function replacement; milliseconds.
CREATE OR REPLACE FUNCTION s3_multipart_part_deleted() RETURNS trigger
    LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND OLD.staging_key = NEW.staging_key THEN
        RETURN NULL;
    END IF;
    IF EXISTS (
        SELECT 1 FROM tenant_residency r
        WHERE r.tenant_id = OLD.tenant_id AND r.state IN ('importing', 'departed')
    ) THEN
        RETURN NULL;
    END IF;
    INSERT INTO s3_multipart_orphans (tenant_id, staging_key)
    VALUES (OLD.tenant_id, OLD.staging_key)
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END;
$$;
