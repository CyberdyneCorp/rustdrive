-- S3 multipart uploads, W2-S3-WRITE (task 2.5, decision C9 of D-4a.6).

-- The cipher the parts are encrypted with: the tenant's cipher when the upload was created.
-- Every part's header names it too; Complete reads the parts back with it, whatever the
-- tenant uses by then. The default is the tenants' own (migration 0002): the gateway always
-- writes the column, and no upload predates it outside tests.
ALTER TABLE s3_multipart_uploads
    ADD COLUMN cipher text NOT NULL DEFAULT 'xchacha20poly1305'
        CHECK (cipher IN ('xchacha20poly1305', 'aes256gcm'));

-- Staged part objects that may outlive their row.
--
-- Abort, Complete and the expiry sweep delete a part's staged object themselves, then its
-- row. A node deleted for good (purge, empty trash) instead drops the uploads rooted at it,
-- with their parts, through the ON DELETE CASCADE of migration 0704, and nothing else would
-- delete their staged objects; a part recorded while its upload is being aborted would be
-- missed the same way. So the trigger below records every deleted part, however it went, and
-- the `s3.multipart_expiry` singleton deletes the object (one already deleted counts as
-- deleted) and then the record.
CREATE TABLE s3_multipart_orphans (
    tenant_id   uuid NOT NULL REFERENCES tenants (id),
    staging_key text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, staging_key)
);

CREATE FUNCTION s3_multipart_part_deleted() RETURNS trigger
    LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO s3_multipart_orphans (tenant_id, staging_key)
    VALUES (OLD.tenant_id, OLD.staging_key)
    ON CONFLICT DO NOTHING;
    RETURN OLD;
END;
$$;

CREATE TRIGGER s3_multipart_parts_deleted
    AFTER DELETE ON s3_multipart_parts
    FOR EACH ROW EXECUTE FUNCTION s3_multipart_part_deleted();
