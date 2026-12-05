-- S3 bucket aliases (design D-4a.2, decision C6 of D-4a.6): an admin-defined bucket name for a
-- folder. Aliases share the bucket namespace with drive slugs (the use case refuses a clash
-- with 409 `name_conflict`) and are S3 only.
CREATE TABLE bucket_aliases (
    tenant_id  uuid NOT NULL REFERENCES tenants (id),
    name       text NOT NULL
        CHECK (name ~ '^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$' AND name <> 'personal'),
    node_id    uuid NOT NULL,
    created_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, name),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX bucket_aliases_by_node ON bucket_aliases (tenant_id, node_id);
