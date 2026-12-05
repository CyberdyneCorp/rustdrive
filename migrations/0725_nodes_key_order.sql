-- Key-order listing for S3 ListObjectsV2 (phase 4a, decision C7 of D-4a.6).
--
-- An S3 key is the `/`-separated path of a node below its bucket root, and listings are in
-- byte order of keys. Within one folder that order is the order of each live child's name with
-- a trailing `/` for folders (`a-z` < `a.txt` < `a/`), compared byte-wise (`COLLATE "C"`). This
-- index serves the ObjectKeyIndex adapter's per-folder pages (`> after`, `starts_with(prefix)`,
-- `LIMIT`) without sorting every child of a large folder.
CREATE INDEX nodes_key_order ON nodes (
    tenant_id,
    parent_id,
    (name || CASE WHEN kind = 'folder' THEN '/' ELSE '' END) COLLATE "C"
) WHERE trashed_at IS NULL AND NOT quarantined AND kind IN ('file', 'folder');
