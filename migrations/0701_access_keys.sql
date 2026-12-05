-- Access keys and app passwords (design D-4a.1, decisions C2, C4, C5 and C16 of D-4a.6).
--
-- The key ID is the S3 access key ID and the WebDAV Basic username; requests name no tenant,
-- so it is unique across the deployment. An S3 secret must stay recoverable for SigV4, so it
-- is sealed with the tenant KEK (`secret_sealed`, `kek_version`); an app password is only
-- compared, so it is kept as an Argon2id PHC string. Revoking deletes the row (and writes
-- `access_key.revoked`); deleting the scope root's node deletes its credentials.
CREATE TABLE access_keys (
    key_id        text PRIMARY KEY CHECK (key_id ~ '^RDK[A-Z2-7]{17}$'),
    tenant_id     uuid NOT NULL REFERENCES tenants (id),
    subject_id    text NOT NULL,
    kind          text NOT NULL CHECK (kind IN ('s3', 'webdav')),
    label         text NOT NULL CHECK (char_length(label) BETWEEN 1 AND 100),
    read_only     boolean NOT NULL DEFAULT false,
    root_node_id  uuid,
    secret_sealed bytea,
    kek_version   integer,
    password_hash text,
    expires_at    timestamptz,
    created_at    timestamptz NOT NULL DEFAULT now(),
    last_used_at  timestamptz,
    FOREIGN KEY (tenant_id, root_node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE,
    CHECK (
        (kind = 's3' AND secret_sealed IS NOT NULL AND kek_version IS NOT NULL
            AND password_hash IS NULL)
        OR (kind = 'webdav' AND password_hash IS NOT NULL AND secret_sealed IS NULL
            AND kek_version IS NULL)
    )
);

-- A user's credentials, newest first (`GET /v1/access-keys`).
CREATE INDEX access_keys_by_subject ON access_keys (tenant_id, subject_id, created_at DESC);
-- The foreign key's cascade on node deletion.
CREATE INDEX access_keys_by_root ON access_keys (tenant_id, root_node_id)
    WHERE root_node_id IS NOT NULL;
