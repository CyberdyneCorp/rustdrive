-- The tenant's label catalog and the labels attached to nodes (labels spec, decision C1).
CREATE TABLE labels (
    tenant_id  uuid NOT NULL REFERENCES tenants (id),
    id         uuid NOT NULL,
    name       text NOT NULL CHECK (name ~ '^[A-Za-z0-9_-]{1,64}$'),
    color      text NOT NULL CHECK (color ~ '^#[0-9a-f]{6}$'),
    created_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id)
);

-- Names are unique within a tenant, compared case-insensitively.
CREATE UNIQUE INDEX labels_name ON labels (tenant_id, lower(name));

CREATE TABLE node_labels (
    tenant_id uuid NOT NULL,
    node_id   uuid NOT NULL,
    label_id  uuid NOT NULL,
    added_by  text NOT NULL,
    added_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, node_id, label_id),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, label_id) REFERENCES labels (tenant_id, id) ON DELETE CASCADE
);

-- `label:<name>` terms and deleting a label (which reports every node it leaves).
CREATE INDEX node_labels_by_label ON node_labels (tenant_id, label_id, node_id);
