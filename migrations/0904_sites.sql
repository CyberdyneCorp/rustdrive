-- Published sites and their immutable snapshots (phase 6, decisions C1 and C15 to C19).
--
-- A site publishes one folder; there is at most one live (not unpublished) site per folder,
-- and a slug is unique among live sites across the installation, since it names the host
-- `<slug>.<sites.domain>`. The folder has no foreign key, like pins (0900). A snapshot lists
-- the live files of the folder at confirmation time and never changes; `blob_id` is what
-- phase 7's blob GC must keep.
CREATE TABLE sites (
    tenant_id           uuid NOT NULL REFERENCES tenants (id),
    id                  uuid NOT NULL,
    folder_id           uuid NOT NULL,
    slug                text NOT NULL CHECK (slug ~ '^[a-z0-9](?:[a-z0-9-]{1,61}[a-z0-9])$'),
    target              text NOT NULL CHECK (target IN ('rustdrive', 'ipfs', 'arweave')),
    state               text NOT NULL DEFAULT 'building' CHECK (state IN (
                            'building', 'published', 'failed', 'unpublished')),
    current_snapshot_id uuid,
    spa_fallback        boolean NOT NULL DEFAULT false,
    listings            boolean NOT NULL DEFAULT false,
    csp                 text CHECK (char_length(csp) BETWEEN 1 AND 4096),
    -- IPFS target only, through DNSLink (C17).
    custom_domain       text CHECK (char_length(custom_domain) BETWEEN 1 AND 253),
    -- IPFS target: the Ed25519 IPNS key sealed under the tenant KEK (associated data: tenant,
    -- KEK version, site ID; C18).
    ipns_key_sealed     bytea,
    ipns_kek_version    integer CHECK (ipns_kek_version >= 1),
    ipns_name           text CHECK (ipns_name ~ '^k[a-z0-9]{7,127}$'),
    ipfs_root_cid       text CHECK (ipfs_root_cid ~ '^b[a-z2-7]{7,127}$'),
    arweave_manifest_id text CHECK (arweave_manifest_id ~ '^[A-Za-z0-9_-]{43}$'),
    -- Recorded and shown, never registered (C19).
    arns_name           text CHECK (char_length(arns_name) BETWEEN 1 AND 64),
    published_by        text NOT NULL,
    published_at        timestamptz NOT NULL DEFAULT now(),
    unpublished_at      timestamptz,
    PRIMARY KEY (tenant_id, id),
    CHECK (custom_domain IS NULL OR target = 'ipfs'),
    CHECK (arns_name IS NULL OR target = 'arweave'),
    CHECK ((ipns_key_sealed IS NULL) = (ipns_kek_version IS NULL)),
    CHECK ((state = 'unpublished') = (unpublished_at IS NOT NULL))
);

-- The installation-wide slug rule, and one live site per folder.
CREATE UNIQUE INDEX sites_live_slug ON sites (slug) WHERE state <> 'unpublished';
CREATE UNIQUE INDEX sites_live_folder ON sites (tenant_id, folder_id)
    WHERE state <> 'unpublished';
-- The sites list, newest first: every site for tenant admins, a publisher's own otherwise.
CREATE INDEX sites_by_time ON sites (tenant_id, published_at DESC, id DESC);
CREATE INDEX sites_by_publisher ON sites (tenant_id, published_by, published_at DESC, id DESC);
-- The `sites.ipns_republish` singleton walks the published IPFS sites across tenants.
CREATE INDEX sites_published_ipfs ON sites (id) WHERE state = 'published' AND target = 'ipfs';

CREATE TABLE site_snapshots (
    tenant_id   uuid NOT NULL,
    id          uuid NOT NULL,
    site_id     uuid NOT NULL,
    file_count  integer NOT NULL CHECK (file_count >= 0),
    total_bytes bigint NOT NULL CHECK (total_bytes >= 0),
    created_by  text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, site_id) REFERENCES sites (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX site_snapshots_by_site ON site_snapshots (tenant_id, site_id, created_at DESC);

-- The current snapshot belongs to the site. Deferred, so a publish may insert the site, the
-- snapshot and the pointer in any order inside its transaction.
ALTER TABLE sites ADD FOREIGN KEY (tenant_id, current_snapshot_id)
    REFERENCES site_snapshots (tenant_id, id) DEFERRABLE INITIALLY DEFERRED;

-- One file of a snapshot. Paths are normalised (`SitePath`: segments joined by `/`, no leading
-- slash) and compared bytewise, so a directory's files are one index range.
CREATE TABLE site_snapshot_files (
    tenant_id   uuid NOT NULL,
    snapshot_id uuid NOT NULL,
    path        text COLLATE "C" NOT NULL CHECK (
                    octet_length(path) BETWEEN 1 AND 1024 AND path !~ '(^/|/$|//)'),
    node_id     uuid NOT NULL,
    version_id  uuid NOT NULL,
    blob_id     uuid NOT NULL,
    size        bigint NOT NULL CHECK (size >= 0),
    mime_type   text NOT NULL CHECK (char_length(mime_type) BETWEEN 1 AND 255),
    PRIMARY KEY (tenant_id, snapshot_id, path),
    FOREIGN KEY (tenant_id, snapshot_id) REFERENCES site_snapshots (tenant_id, id)
        ON DELETE CASCADE
);

-- Phase 7's blob GC keeps every blob a snapshot names.
CREATE INDEX site_snapshot_files_by_blob ON site_snapshot_files (tenant_id, blob_id);
