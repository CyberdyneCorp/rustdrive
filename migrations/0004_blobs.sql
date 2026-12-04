-- Encrypted content objects. Refcounts are exact; garbage collection arrives in phase 7.
CREATE TABLE blobs (
    tenant_id    uuid NOT NULL REFERENCES tenants (id),
    id           uuid NOT NULL,
    -- HMAC(locator secret, sha256(plaintext)); NULL for confidential blobs (no dedup).
    locator      bytea,
    object_key   text NOT NULL,
    size         bigint NOT NULL CHECK (size >= 0),
    refcount     bigint NOT NULL DEFAULT 0 CHECK (refcount >= 0),
    -- DEK wrapped by the tenant KEK; NULL once shredded.
    wrapped_dek  bytea,
    kek_version  integer NOT NULL,
    cipher       text NOT NULL CHECK (cipher IN ('xchacha20poly1305', 'aes256gcm')),
    segment_size integer NOT NULL CHECK (segment_size > 0),
    confidential boolean NOT NULL DEFAULT false,
    state        text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'destroyed')),
    created_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, kek_version) REFERENCES tenant_keks (tenant_id, version),
    CHECK ((state = 'destroyed') = (wrapped_dek IS NULL)),
    CHECK (NOT confidential OR locator IS NULL)
);

CREATE UNIQUE INDEX blobs_by_locator ON blobs (tenant_id, locator) WHERE locator IS NOT NULL;
CREATE UNIQUE INDEX blobs_by_object_key ON blobs (tenant_id, object_key);
-- Rotation walks a tenant's live blobs of one KEK version in id order.
CREATE INDEX blobs_by_kek ON blobs (tenant_id, kek_version, id) WHERE state = 'active';
