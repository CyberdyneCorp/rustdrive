-- Upload hooks: components, bindings and runs (phase 5, decisions C1 and C15 to C19).
--
-- A component's bytes live in `wasm`: code an admin uploaded, not user content, so they have
-- no blob key, no encryption and no garbage collection. `version` is n + 1 per name; the name
-- owns the metadata namespace `hook.<name>` (a `HookName`).
CREATE TABLE hook_components (
    tenant_id   uuid NOT NULL REFERENCES tenants (id),
    id          uuid NOT NULL,
    name        text NOT NULL
        CHECK (name ~ '^[a-z][a-z0-9_]*$' AND char_length(name) <= 123),
    version     integer NOT NULL CHECK (version >= 1),
    sha256      text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    wit_version text NOT NULL CHECK (char_length(wit_version) BETWEEN 1 AND 32),
    size        bigint NOT NULL CHECK (size = octet_length(wasm)),
    wasm        bytea NOT NULL,
    created_by  text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, name, version)
);

-- A component version bound to a trigger. Deleting the filter folder deletes the binding; a
-- component that a binding or a run names cannot be deleted.
CREATE TABLE hook_bindings (
    tenant_id    uuid NOT NULL,
    id           uuid NOT NULL,
    component_id uuid NOT NULL,
    trigger      text NOT NULL CHECK (trigger IN ('pre_commit', 'post_commit')),
    folder_id    uuid,
    mime_types   text[] NOT NULL DEFAULT '{}' CHECK (cardinality(mime_types) <= 50),
    min_size     bigint CHECK (min_size >= 0),
    max_size     bigint CHECK (max_size >= 0),
    priority     integer NOT NULL DEFAULT 0,
    enabled      boolean NOT NULL DEFAULT false,
    fail_open    boolean NOT NULL DEFAULT false,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, component_id) REFERENCES hook_components (tenant_id, id),
    FOREIGN KEY (tenant_id, folder_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE,
    CHECK (min_size IS NULL OR max_size IS NULL OR min_size <= max_size)
);

-- The upload path's lookup: a tenant's enabled bindings of a trigger, in run order.
CREATE INDEX hook_bindings_enabled ON hook_bindings (tenant_id, trigger, priority, id)
    WHERE enabled;
CREATE INDEX hook_bindings_by_component ON hook_bindings (tenant_id, component_id);
-- The foreign key's cascade on node deletion.
CREATE INDEX hook_bindings_by_folder ON hook_bindings (tenant_id, folder_id)
    WHERE folder_id IS NOT NULL;

-- One run. Node and version have no foreign keys: a rejected new file never existed, and a run
-- outlives a deleted file. `binding_id` is NULL for test runs, and becomes NULL when its
-- binding is deleted.
CREATE TABLE hook_runs (
    tenant_id    uuid NOT NULL,
    id           uuid NOT NULL,
    binding_id   uuid,
    component_id uuid NOT NULL,
    trigger      text NOT NULL CHECK (trigger IN ('pre_commit', 'post_commit', 'test')),
    node_id      uuid,
    version_id   uuid,
    outcome      text NOT NULL CHECK (outcome IN (
                     'accepted', 'rejected', 'completed', 'failed', 'trapped', 'timeout',
                     'limit_exceeded', 'crashed')),
    reason       text CHECK (octet_length(reason) <= 1024),
    fuel         bigint NOT NULL DEFAULT 0 CHECK (fuel >= 0),
    duration_ms  bigint NOT NULL DEFAULT 0 CHECK (duration_ms >= 0),
    error        text,
    created_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, component_id) REFERENCES hook_components (tenant_id, id),
    FOREIGN KEY (tenant_id, binding_id) REFERENCES hook_bindings (tenant_id, id)
        ON DELETE SET NULL (binding_id),
    CHECK (trigger <> 'test' OR binding_id IS NULL)
);

-- A component's runs, newest first (`GET /v1/hooks/{id}/runs`).
CREATE INDEX hook_runs_by_component
    ON hook_runs (tenant_id, component_id, created_at DESC, id DESC);
-- Post-commit retries skip bindings that already completed for the version (C18).
CREATE INDEX hook_runs_completed ON hook_runs (tenant_id, version_id, binding_id)
    WHERE outcome = 'completed';
-- The `hooks.run_retention` singleton runs across tenants (C20).
CREATE INDEX hook_runs_retention ON hook_runs (created_at);
