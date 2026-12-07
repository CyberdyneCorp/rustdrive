-- Blob-store objects that no row names (phase 7, streams.md S9): `blob.reconcile` records when
-- it first saw each one and deletes it once it is still an orphan the GC grace period later.
-- A sighting not refreshed by a full pass is pruned, so an object that was named again starts
-- a new grace period if it becomes an orphan later.
CREATE TABLE blob_orphan_sightings (
    tenant_id     uuid NOT NULL REFERENCES tenants (id),
    object_key    text NOT NULL,
    first_seen_at timestamptz NOT NULL,
    last_seen_at  timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, object_key),
    CHECK (last_seen_at >= first_seen_at)
);

-- Reconciliation asks whether an upload or a staged S3 part still names a staging object.
CREATE INDEX uploads_by_staging_key ON uploads (tenant_id, staging_key);
CREATE INDEX s3_multipart_parts_by_staging_key ON s3_multipart_parts (tenant_id, staging_key);
