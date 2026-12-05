-- Namespaced metadata (design D-3.2, decisions C1, C4, C5).

-- Registered JSON Schemas: each registration is the namespace's next version; the latest
-- validates new writes, and a document keeps the version it was validated against.
CREATE TABLE metadata_schemas (
    tenant_id  uuid NOT NULL REFERENCES tenants (id),
    namespace  text NOT NULL CHECK (char_length(namespace) BETWEEN 3 AND 128),
    version    integer NOT NULL CHECK (version >= 1),
    schema     jsonb NOT NULL,
    created_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, namespace, version)
);

-- One JSON object per node and namespace. `system.labels` is virtual and never stored (C4).
CREATE TABLE metadata (
    tenant_id      uuid NOT NULL,
    node_id        uuid NOT NULL,
    namespace      text NOT NULL
        CHECK (char_length(namespace) BETWEEN 3 AND 128 AND namespace <> 'system.labels'),
    doc            jsonb NOT NULL CHECK (jsonb_typeof(doc) = 'object'),
    -- The schema version the document was validated against; NULL when none was registered.
    schema_version integer,
    -- Bumped on every write; the ETag derives from it (C5).
    revision       bigint NOT NULL DEFAULT 1 CHECK (revision >= 1),
    updated_by     text NOT NULL,
    updated_at     timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, node_id, namespace),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, namespace, schema_version)
        REFERENCES metadata_schemas (tenant_id, namespace, version)
);

-- Equality terms compile to `doc @> $1` (D-3.2). A jsonb_path_ops GIN index cannot lead with
-- tenant_id; the search SQL scopes by tenant and drive besides.
CREATE INDEX metadata_doc ON metadata USING gin (doc jsonb_path_ops);
-- Range terms and `exists` by namespace.
CREATE INDEX metadata_by_namespace ON metadata (tenant_id, namespace, node_id);
