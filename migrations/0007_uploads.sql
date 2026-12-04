-- Durable tus upload state, so any API node can take the next chunk.
CREATE TABLE uploads (
    tenant_id    uuid NOT NULL REFERENCES tenants (id),
    id           uuid NOT NULL,
    created_by   text NOT NULL,
    target_kind  text NOT NULL CHECK (target_kind IN ('new_file', 'new_version')),
    -- new_file: parent folder and name; new_version: the file.
    parent_id    uuid,
    name         text,
    file_id      uuid,
    mime_type    text NOT NULL,
    length       bigint NOT NULL CHECK (length >= 0),
    "offset"     bigint NOT NULL DEFAULT 0 CHECK ("offset" >= 0 AND "offset" <= length),
    staging_key  text NOT NULL,
    multipart_id text,
    -- [{"number": 1, "etag": "..."}]
    parts        jsonb NOT NULL DEFAULT '[]',
    -- Random DEK (decision A7) wrapped by the tenant KEK.
    wrapped_dek  bytea NOT NULL,
    kek_version  integer NOT NULL,
    cipher       text NOT NULL CHECK (cipher IN ('xchacha20poly1305', 'aes256gcm')),
    -- Encryptor checkpoint and SHA-256 midstate, sealed under the tenant KEK at kek_version.
    -- Never under the upload's DEK: its nonce space belongs to the blob's STREAM segments.
    sealed_state bytea NOT NULL,
    state        text NOT NULL DEFAULT 'active'
                 CHECK (state IN ('active', 'committing', 'completed', 'aborted')),
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, kek_version) REFERENCES tenant_keks (tenant_id, version),
    CHECK (
        (target_kind = 'new_file' AND parent_id IS NOT NULL AND name IS NOT NULL AND file_id IS NULL)
        OR (target_kind = 'new_version' AND file_id IS NOT NULL AND parent_id IS NULL AND name IS NULL)
    )
);

CREATE INDEX uploads_expiry ON uploads (expires_at) WHERE state IN ('active', 'committing');
