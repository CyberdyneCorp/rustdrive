-- File requests: upload-only links to a folder (design D-2.6). Resolved locally from the
-- token's SHA-256, never through the ReBAC graph.
CREATE TABLE file_requests (
    tenant_id          uuid NOT NULL,
    id                 uuid NOT NULL,
    drive_id           uuid NOT NULL,
    folder_id          uuid NOT NULL,
    title              text NOT NULL CHECK (length(title) BETWEEN 1 AND 255),
    instructions       text CHECK (length(instructions) <= 4000),
    max_file_bytes     bigint CHECK (max_file_bytes > 0),
    max_files          integer CHECK (max_files > 0),
    max_total_bytes    bigint CHECK (max_total_bytes > 0),
    -- Empty: any type. Entries such as `application/pdf` or `image/*`.
    allowed_mime_types text[] NOT NULL DEFAULT '{}',
    require_sign_in    boolean NOT NULL DEFAULT false,
    token_hash         bytea NOT NULL CHECK (octet_length(token_hash) = 32),
    expires_at         timestamptz,
    closed_at          timestamptz,
    -- Accepted uploads so far, for the limits.
    uploads            integer NOT NULL DEFAULT 0 CHECK (uploads >= 0),
    bytes              bigint NOT NULL DEFAULT 0 CHECK (bytes >= 0),
    created_by         text NOT NULL,
    created_at         timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, drive_id) REFERENCES drives (tenant_id, id),
    FOREIGN KEY (tenant_id, folder_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX file_requests_token ON file_requests (token_hash);
CREATE INDEX file_requests_by_folder
    ON file_requests (tenant_id, folder_id, created_at DESC, id DESC);

-- One row per upload received through a request. The node stays quarantined until scanned.
CREATE TABLE file_request_uploads (
    tenant_id     uuid NOT NULL,
    id            uuid NOT NULL,
    request_id    uuid NOT NULL,
    node_id       uuid NOT NULL,
    -- Shown as given, unverified, for anonymous uploaders.
    uploader_name text NOT NULL CHECK (length(uploader_name) BETWEEN 1 AND 255),
    -- Set when the uploader was signed in.
    uploader_id   text,
    size          bigint NOT NULL CHECK (size >= 0),
    received_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, request_id) REFERENCES file_requests (tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX file_request_uploads_by_request
    ON file_request_uploads (tenant_id, request_id, received_at);
CREATE INDEX file_request_uploads_by_node ON file_request_uploads (tenant_id, node_id);
