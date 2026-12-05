-- WebDAV locks (design D-4a.3, decision C14 of D-4a.6), shared by every node. Expired rows are
-- ignored when read and deleted by the `dav.lock_sweep` singleton.
CREATE TABLE dav_locks (
    tenant_id  uuid NOT NULL REFERENCES tenants (id),
    token      text NOT NULL CHECK (token ~ '^urn:uuid:[0-9a-f-]{36}$'),
    node_id    uuid NOT NULL,
    owner_id   text NOT NULL,
    -- The client's DAV:owner element, returned on lock discovery.
    owner_info text CHECK (octet_length(owner_info) <= 4096),
    scope      text NOT NULL CHECK (scope IN ('exclusive', 'shared')),
    depth      text NOT NULL CHECK (depth IN ('0', 'infinity')),
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, token),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE
);

-- The locks on a node (and, through the node's ancestors, the ones covering it).
CREATE INDEX dav_locks_by_node ON dav_locks (tenant_id, node_id, expires_at);
-- The sweep's work list, across tenants.
CREATE INDEX dav_locks_expiry ON dav_locks (expires_at);
