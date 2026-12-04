-- Direct grants on nodes (design D-2.2, D-2.4). The ReBAC graph decides access; these rows are
-- the source of the permissions listing and of the relationship writes that put each grant
-- into the graph. Inherited grants are not stored: they are the grants of ancestors.
CREATE TABLE permissions (
    tenant_id    uuid NOT NULL,
    id           uuid NOT NULL,
    node_id      uuid NOT NULL,
    subject_kind text NOT NULL CHECK (subject_kind IN ('user', 'group', 'org')),
    -- A user's identity-provider subject, a group's id, or the organization's id.
    subject_id   text NOT NULL CHECK (length(subject_id) BETWEEN 1 AND 255),
    role         text NOT NULL CHECK (role IN ('viewer', 'commenter', 'editor', 'owner')),
    granted_by   text NOT NULL,
    granted_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE,
    -- Groups hold viewer or editor; the organization viewer only (invalid_role_for_subject).
    CHECK (subject_kind <> 'group' OR role IN ('viewer', 'editor')),
    CHECK (subject_kind <> 'org' OR role = 'viewer')
);

-- One direct grant per subject and node: granting again changes the role.
CREATE UNIQUE INDEX permissions_one_per_subject
    ON permissions (tenant_id, node_id, subject_kind, subject_id);
-- Listing a node's grants, and those of its ancestors for the inherited part.
CREATE INDEX permissions_by_node ON permissions (tenant_id, node_id);
-- The last-owner rule locks a node's owners.
CREATE INDEX permissions_owners ON permissions (tenant_id, node_id) WHERE role = 'owner';
-- Deleting a group or a user's grants.
CREATE INDEX permissions_by_subject ON permissions (tenant_id, subject_kind, subject_id);

-- "Shared with me" for user grants, written in the same transaction as the grant. Group and
-- organization shares come from lookup-resources instead.
CREATE TABLE share_index (
    tenant_id    uuid NOT NULL,
    subject_kind text NOT NULL CHECK (subject_kind IN ('user', 'group', 'org')),
    subject_id   text NOT NULL,
    node_id      uuid NOT NULL,
    role         text NOT NULL CHECK (role IN ('viewer', 'commenter', 'editor', 'owner')),
    shared_by    text NOT NULL,
    shared_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, subject_kind, subject_id, node_id),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE
);

-- Newest share first, keyset-paginated on (shared_at, node_id).
CREATE INDEX share_index_listing
    ON share_index (tenant_id, subject_kind, subject_id, shared_at DESC, node_id DESC);
CREATE INDEX share_index_by_node ON share_index (tenant_id, node_id);
