-- Tenants (one per Pyloros organization) and their key-encryption keys (decision A11).
-- Every tenant-scoped table carries tenant_id and keys on (tenant_id, id), so a foreign key can
-- never join rows of two tenants.
CREATE TABLE tenants (
    id                         uuid PRIMARY KEY,
    org_id                     text NOT NULL UNIQUE,
    name                       text NOT NULL,
    -- Short, stable prefix for object keys: t/{short_id}/...
    short_id                   text NOT NULL UNIQUE,
    cipher                     text NOT NULL DEFAULT 'xchacha20poly1305'
                               CHECK (cipher IN ('xchacha20poly1305', 'aes256gcm')),
    kms_key_id                 text NOT NULL,
    -- KMS-wrapped 256-bit secrets (decision A8: locator and object key use distinct secrets).
    convergence_secret_wrapped bytea NOT NULL,
    locator_secret_wrapped     bytea NOT NULL,
    object_secret_wrapped      bytea NOT NULL,
    quota_bytes                bigint CHECK (quota_bytes IS NULL OR quota_bytes >= 0),
    created_at                 timestamptz NOT NULL DEFAULT now()
);

-- KEK versions. A rotation adds a version and re-wraps DEKs; shredding destroys one.
CREATE TABLE tenant_keks (
    tenant_id  uuid NOT NULL REFERENCES tenants (id),
    version    integer NOT NULL CHECK (version >= 1),
    -- KMS-wrapped KEK; NULL once destroyed.
    wrapped    bytea,
    kms_key_id text NOT NULL,
    state      text NOT NULL CHECK (state IN ('active', 'retired', 'destroyed')),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, version),
    CHECK ((state = 'destroyed') = (wrapped IS NULL))
);

CREATE UNIQUE INDEX tenant_keks_one_active ON tenant_keks (tenant_id) WHERE state = 'active';

-- Resumable DEK re-wrap progress.
CREATE TABLE key_rotations (
    tenant_id    uuid NOT NULL REFERENCES tenants (id),
    id           uuid NOT NULL,
    from_version integer NOT NULL,
    to_version   integer NOT NULL,
    state        text NOT NULL CHECK (state IN ('running', 'completed', 'failed')),
    -- Last blob re-wrapped, in id order; the job resumes after it.
    resume_after uuid,
    rewrapped    bigint NOT NULL DEFAULT 0 CHECK (rewrapped >= 0),
    started_by   text NOT NULL,
    started_at   timestamptz NOT NULL DEFAULT now(),
    finished_at  timestamptz,
    error        text,
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, from_version) REFERENCES tenant_keks (tenant_id, version),
    FOREIGN KEY (tenant_id, to_version) REFERENCES tenant_keks (tenant_id, version),
    CHECK (to_version > from_version)
);

CREATE UNIQUE INDEX key_rotations_one_running ON key_rotations (tenant_id) WHERE state = 'running';
