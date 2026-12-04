-- File versions. Numbers are per file, starting at 1.
CREATE TABLE versions (
    tenant_id    uuid NOT NULL,
    id           uuid NOT NULL,
    node_id      uuid NOT NULL,
    number       integer NOT NULL CHECK (number >= 1),
    blob_id      uuid NOT NULL,
    size         bigint NOT NULL CHECK (size >= 0),
    mime_type    text NOT NULL,
    label        text,
    keep_forever boolean NOT NULL DEFAULT false,
    created_by   text NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, node_id, number),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, blob_id) REFERENCES blobs (tenant_id, id)
);

CREATE INDEX versions_by_blob ON versions (tenant_id, blob_id);

-- A file and its first version are inserted in one transaction.
ALTER TABLE nodes
    ADD CONSTRAINT nodes_current_version_fk FOREIGN KEY (tenant_id, current_version_id)
    REFERENCES versions (tenant_id, id) DEFERRABLE INITIALLY DEFERRED;
