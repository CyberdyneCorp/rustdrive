-- IPFS pins, remote pinning settings and worker heartbeats (phase 6, decisions C1, C2, C5 and
-- C7).
--
-- A pin is a per-file-version record, never a column of `blobs`: a blob is shared by every
-- version and file of the tenant with the same plaintext (convergent dedup), so one file's
-- unpin must not drop another file's pin. The node, version and blob have no foreign keys, so
-- a purged version leaves a detectable orphan for the `ipfs.orphan_sweep` singleton and
-- phase 1's purge paths do not change. The pin on the IPFS node is per CID: it is released
-- only when no live record of the tenant names the CID. Pins carry ciphertext only.
CREATE TABLE ipfs_pins (
    tenant_id         uuid NOT NULL REFERENCES tenants (id),
    id                uuid NOT NULL,
    node_id           uuid NOT NULL,
    version_id        uuid NOT NULL,
    blob_id           uuid NOT NULL,
    -- CIDv1 in lower-case base32, known once the job has added and verified the content.
    cid               text CHECK (cid ~ '^b[a-z2-7]{7,127}$'),
    state             text NOT NULL DEFAULT 'pinning' CHECK (state IN (
                          'pinning', 'pinned', 'failed', 'unpinning', 'unpinned')),
    -- Why the pin failed (`cid_mismatch`, ...); never content.
    reason            text CHECK (char_length(reason) BETWEEN 1 AND 256),
    requested_by      text NOT NULL,
    remote_state      text CHECK (remote_state IN ('queued', 'pinning', 'pinned', 'failed')),
    remote_request_id text CHECK (char_length(remote_request_id) BETWEEN 1 AND 256),
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    CHECK (state <> 'pinned' OR cid IS NOT NULL),
    CHECK (state <> 'failed' OR reason IS NOT NULL)
);

-- One live record per file version.
CREATE UNIQUE INDEX ipfs_pins_live_version ON ipfs_pins (tenant_id, node_id, version_id)
    WHERE state IN ('pinning', 'pinned', 'unpinning');
-- A file's records, newest first (storage state).
CREATE INDEX ipfs_pins_by_file ON ipfs_pins (tenant_id, node_id, created_at DESC, id DESC);
-- The live records naming a CID: the node's pin is released when there are none.
CREATE INDEX ipfs_pins_live_cid ON ipfs_pins (tenant_id, cid)
    WHERE state IN ('pinning', 'pinned', 'unpinning') AND cid IS NOT NULL;
-- The orphan sweep's join to `versions`.
CREATE INDEX ipfs_pins_live_versions ON ipfs_pins (tenant_id, version_id)
    WHERE state IN ('pinning', 'pinned', 'unpinning');

-- A tenant's remote Pinning Service API. The endpoint is checked by the egress guard with the
-- tenant allowlist; the access token is sealed under the tenant KEK (associated data: tenant,
-- KEK version) and never returned.
CREATE TABLE ipfs_remote_pinning (
    tenant_id    uuid PRIMARY KEY REFERENCES tenants (id),
    endpoint     text NOT NULL CHECK (endpoint ~ '^https://' AND char_length(endpoint) <= 2048),
    token_sealed bytea NOT NULL,
    kek_version  integer NOT NULL CHECK (kek_version >= 1),
    enabled      boolean NOT NULL DEFAULT true,
    updated_by   text NOT NULL,
    updated_at   timestamptz NOT NULL DEFAULT now()
);

-- Installation-wide: each worker upserts its row every 15 s. Readiness fails in `sidecar`
-- mode when another worker was seen within 60 s (C7), since only IPFS Cluster replicates the
-- pin set.
CREATE TABLE ipfs_worker_heartbeats (
    node_id  text PRIMARY KEY CHECK (char_length(node_id) BETWEEN 1 AND 128),
    mode     text NOT NULL CHECK (mode IN ('off', 'sidecar', 'cluster')),
    endpoint text CHECK (char_length(endpoint) <= 2048),
    seen_at  timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX ipfs_worker_heartbeats_seen ON ipfs_worker_heartbeats (seen_at);
