-- The folder tree. Depth and the ltree path are maintained by the repository on insert and move.
CREATE TABLE nodes (
    tenant_id          uuid NOT NULL,
    id                 uuid NOT NULL,
    drive_id           uuid NOT NULL,
    -- NULL only for a drive root.
    parent_id          uuid,
    kind               text NOT NULL CHECK (kind IN ('folder', 'file', 'shortcut')),
    shortcut_target_id uuid,
    -- Byte-compared, case-sensitive; validated by the domain (1..255 bytes, no '/').
    name               text NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 255),
    -- Root to node, one label per node id (hex, no dashes).
    path               ltree NOT NULL,
    depth              smallint NOT NULL CHECK (depth >= 0),
    mime_type          text,
    size               bigint NOT NULL DEFAULT 0 CHECK (size >= 0),
    -- Foreign key added in 0006 (versions reference nodes too).
    current_version_id uuid,
    description        text,
    confidential       boolean NOT NULL DEFAULT false,
    -- Bumped on every change of the node's own state; the ETag derives from it.
    revision           bigint NOT NULL DEFAULT 1 CHECK (revision >= 1),
    trashed_at         timestamptz,
    trashed_by         text,
    -- The node the user trashed; descendants trashed with it share it.
    trash_root_id      uuid,
    created_by         text NOT NULL,
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, drive_id) REFERENCES drives (tenant_id, id),
    FOREIGN KEY (tenant_id, parent_id) REFERENCES nodes (tenant_id, id),
    CHECK ((parent_id IS NULL) = (depth = 0)),
    CHECK ((kind = 'shortcut') = (shortcut_target_id IS NOT NULL)),
    CHECK (NOT confidential OR kind = 'folder'),
    CHECK ((trashed_at IS NULL) = (trashed_by IS NULL)),
    CHECK ((trashed_at IS NULL) = (trash_root_id IS NULL))
);

-- Live sibling names are unique; trashed nodes keep their name until restored.
CREATE UNIQUE INDEX nodes_live_sibling_name ON nodes (tenant_id, parent_id, name)
    WHERE trashed_at IS NULL AND parent_id IS NOT NULL;
CREATE INDEX nodes_children ON nodes (tenant_id, parent_id);
CREATE INDEX nodes_path ON nodes USING gist (path);
-- Trash listing and the purge job look only at the nodes the user trashed.
CREATE INDEX nodes_trash ON nodes (tenant_id, drive_id, trashed_at) WHERE trash_root_id = id;
CREATE INDEX nodes_trash_expiry ON nodes (trashed_at) WHERE trash_root_id = id;

-- drives.root_id: a drive and its root are inserted in one transaction.
ALTER TABLE drives
    ADD CONSTRAINT drives_root_fk FOREIGN KEY (tenant_id, root_id) REFERENCES nodes (tenant_id, id)
    DEFERRABLE INITIALLY DEFERRED;

-- Per-user stars (replaces the architecture's starred_by[] column, decision A11).
CREATE TABLE node_stars (
    tenant_id  uuid NOT NULL,
    subject_id text NOT NULL,
    node_id    uuid NOT NULL,
    starred_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, subject_id, node_id),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE
);
