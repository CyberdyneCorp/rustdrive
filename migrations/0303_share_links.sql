-- Share links (design D-2.3, decision B8). Resolved locally from the token's SHA-256, never
-- through the ReBAC graph; the token itself is never stored.
CREATE TABLE share_links (
    tenant_id     uuid NOT NULL,
    id            uuid NOT NULL,
    drive_id      uuid NOT NULL,
    -- The linked node: the root of the subtree the link opens.
    node_id       uuid NOT NULL,
    role          text NOT NULL CHECK (role IN ('view', 'comment', 'edit')),
    token_hash    bytea NOT NULL CHECK (octet_length(token_hash) = 32),
    -- Argon2id PHC string; NULL when the link has no password.
    password_hash text,
    expires_at    timestamptz,
    max_downloads integer CHECK (max_downloads > 0),
    downloads     integer NOT NULL DEFAULT 0 CHECK (downloads >= 0),
    created_by    text NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    revoked_at    timestamptz,
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, drive_id) REFERENCES drives (tenant_id, id),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE
);

-- Token lookup arrives without a tenant: the hash is unique across the deployment.
CREATE UNIQUE INDEX share_links_token ON share_links (token_hash);
-- A node's links, newest first.
CREATE INDEX share_links_by_node ON share_links (tenant_id, node_id, created_at DESC, id DESC);
