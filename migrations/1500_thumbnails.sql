-- Thumbnails (change `thumbnails-previews`, decisions TH5, TH7, TH8 and TH15): what is known about
-- the thumbnail of a content, one row per source blob and size.
--
--   ready     the picture is blob `blob_id`, an ordinary row of `blobs` with its own object, a
--             random key and no locator; `width` and `height` are its pixels.
--   refused   the file's own fault (not a picture, damaged, over a limit, the decoder crashed):
--             not tried again until a decoder newer than `decoder_version`.
--   failed    not the file's fault, or a timeout: tried again from `retry_at`.
--
-- A thumbnail being made is a `thumbnail` job, not a row. Copies, restored versions and
-- identical uploads share their blob, so they share its row.
--
-- Neither foreign key cascades: `drop_thumbnails` deletes the row, destroys the picture's key and
-- releases its reference in the transaction that shreds or collects the source, so blob GC
-- deleting a source that still has a row fails loudly instead of leaving a picture behind.
--
-- A tenant table on the tenant's shard: the move manifest copies it after `blobs` (rule `Copy`,
-- purge `Rows`), so an online move publishes it and gets 1202's tracking trigger, and the
-- replication role may read it (1204). The picture's object does not move: shards share the
-- bucket.
--
-- Duration: one empty table; milliseconds. The foreign keys take a SHARE ROW EXCLUSIVE lock on
-- `tenants` and `blobs`, which blocks their writes until the migration commits; a lock not
-- granted within 10 s fails it (run it again).
SET LOCAL lock_timeout = '10s';

CREATE TABLE thumbnails (
    tenant_id       uuid NOT NULL REFERENCES tenants (id),
    source_blob_id  uuid NOT NULL,
    -- The longer side asked for, in pixels (TH3: 512).
    size            integer NOT NULL CHECK (size BETWEEN 16 AND 4096),
    state           text NOT NULL CHECK (state IN ('ready', 'refused', 'failed')),
    blob_id         uuid,
    width           integer CHECK (width BETWEEN 1 AND 4096),
    height          integer CHECK (height BETWEEN 1 AND 4096),
    reason          text CHECK (reason IN ('unsupported', 'damaged', 'too_large', 'memory',
                                           'crashed', 'timeout', 'error')),
    -- The renderer's version that recorded the row.
    decoder_version integer NOT NULL CHECK (decoder_version >= 1),
    retry_at        timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, source_blob_id, size),
    FOREIGN KEY (tenant_id, source_blob_id) REFERENCES blobs (tenant_id, id),
    FOREIGN KEY (tenant_id, blob_id) REFERENCES blobs (tenant_id, id),
    CHECK ((state = 'ready') = (blob_id IS NOT NULL)),
    CHECK ((state = 'ready') = (width IS NOT NULL AND height IS NOT NULL)),
    CHECK ((state = 'ready') = (reason IS NULL)),
    CHECK ((state = 'failed') = (retry_at IS NOT NULL)),
    CHECK (state <> 'refused' OR reason IN ('unsupported', 'damaged', 'too_large', 'memory',
                                            'crashed')),
    CHECK (state <> 'failed' OR reason IN ('timeout', 'error')),
    CHECK (blob_id IS DISTINCT FROM source_blob_id)
);

-- The key behind the foreign key to the picture: deleting a blob row (GC) looks it up here.
CREATE UNIQUE INDEX thumbnails_by_blob ON thumbnails (tenant_id, blob_id) WHERE blob_id IS NOT NULL;

-- 1202's tracking trigger on the new published table (its primary key, tenant first).
CREATE TRIGGER rustdrive_move_track_applied AFTER INSERT OR UPDATE OR DELETE ON thumbnails
    FOR EACH ROW EXECUTE FUNCTION rustdrive_move_track_applied(
        'tenant_id', 'tenant_id', 'source_blob_id', 'size');
ALTER TABLE thumbnails ENABLE REPLICA TRIGGER rustdrive_move_track_applied;

-- The replication role reads the new published table too (a no-op without the role).
SELECT rustdrive_grant_replication();
