-- Arweave archives and tenant credits (phase 6, decisions C1, C2, C10 and C12).
--
-- An archive is a per-file-version record like a pin (0900): no foreign keys to the node,
-- version or blob. A full archive carries the stored ciphertext; an anchor-only archive the
-- plaintext SHA-256, size, MIME type and time. Every item is signed by the one installation
-- wallet. Amounts are winston (10^-12 AR).
CREATE TABLE arweave_archives (
    tenant_id     uuid NOT NULL REFERENCES tenants (id),
    id            uuid NOT NULL,
    node_id       uuid NOT NULL,
    version_id    uuid NOT NULL,
    blob_id       uuid NOT NULL,
    mode          text NOT NULL CHECK (mode IN ('full', 'anchor')),
    state         text NOT NULL DEFAULT 'pending' CHECK (state IN (
                      'pending', 'submitted', 'confirmed', 'failed')),
    cost          bigint NOT NULL CHECK (cost >= 0),
    item_id       text CHECK (item_id ~ '^[A-Za-z0-9_-]{43}$'),
    bundle_tx     text CHECK (bundle_tx ~ '^[A-Za-z0-9_-]{43}$'),
    confirmations integer NOT NULL DEFAULT 0 CHECK (confirmations >= 0),
    requested_by  text NOT NULL,
    failed_reason text CHECK (char_length(failed_reason) BETWEEN 1 AND 256),
    created_at    timestamptz NOT NULL DEFAULT now(),
    submitted_at  timestamptz,
    updated_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    CHECK (state IN ('pending', 'failed') OR item_id IS NOT NULL),
    CHECK (state <> 'failed' OR failed_reason IS NOT NULL)
);

-- A file's archives, newest first (storage state).
CREATE INDEX arweave_archives_by_file
    ON arweave_archives (tenant_id, node_id, created_at DESC, id DESC);

-- A tenant's balance. It never goes below zero: a reservation locks this row and takes the
-- estimate, or fails with 402 `insufficient_credits`.
CREATE TABLE tenant_credits (
    tenant_id  uuid PRIMARY KEY REFERENCES tenants (id),
    balance    bigint NOT NULL DEFAULT 0 CHECK (balance >= 0),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- Every movement of credits. A grant names no reference; a reservation names the archive,
-- checkpoint anchor or site snapshot it pays for, and ends once, settled or refunded.
CREATE TABLE credit_ledger (
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    id        bigint GENERATED ALWAYS AS IDENTITY,
    kind      text NOT NULL CHECK (kind IN ('grant', 'reserve', 'settle', 'refund')),
    amount    bigint NOT NULL CHECK (amount >= 0),
    ref_kind  text CHECK (ref_kind IN ('arweave_archive', 'audit_anchor', 'site_snapshot')),
    ref_id    uuid,
    actor     text,
    at        timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    CHECK ((kind = 'grant') = (ref_kind IS NULL)),
    CHECK ((ref_kind IS NULL) = (ref_id IS NULL))
);

-- The ledger, newest first (`GET /v1/admin/credits`).
CREATE INDEX credit_ledger_by_time ON credit_ledger (tenant_id, at DESC, id DESC);
-- One reservation per reference, and it ends at most once.
CREATE UNIQUE INDEX credit_ledger_one_reservation ON credit_ledger (tenant_id, ref_kind, ref_id)
    WHERE kind = 'reserve';
CREATE UNIQUE INDEX credit_ledger_one_end ON credit_ledger (tenant_id, ref_kind, ref_id)
    WHERE kind IN ('settle', 'refund');
