-- Anchored annotations on files (design D-3.5, decision C1).
CREATE TABLE annotations (
    tenant_id   uuid NOT NULL,
    id          uuid NOT NULL,
    node_id     uuid NOT NULL,
    -- The version annotated. No foreign key: an annotation outlives a deleted version and then
    -- reads `on_current_version: false`.
    version_id  uuid NOT NULL,
    -- `{"type": "text_range" | "bbox" | "time_range", ...}`, validated by the domain.
    anchor      jsonb NOT NULL CHECK (jsonb_typeof(anchor) = 'object' AND anchor ? 'type'),
    -- A JSON object of at most 32 KiB serialized (`AnnotationBody`); the cap is the domain's.
    body        jsonb NOT NULL CHECK (jsonb_typeof(body) = 'object'),
    author      text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    edited_at   timestamptz,
    resolved_by text,
    resolved_at timestamptz,
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE,
    CHECK ((resolved_by IS NULL) = (resolved_at IS NULL))
);

-- A file's annotations, oldest first.
CREATE INDEX annotations_by_node ON annotations (tenant_id, node_id, created_at, id);
