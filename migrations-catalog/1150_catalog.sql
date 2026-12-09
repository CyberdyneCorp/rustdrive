-- The catalog (phase 8, decisions T2, T3, T7, T8): which shard holds each tenant, the
-- tenant-less routing keys, and the shard registry.
--
-- These migrations run in schema `rustdrive_catalog` (the catalog pool's `search_path`), so the
-- catalog keeps its own `_sqlx_migrations` even when it shares a database with shard `s0`.
-- The catalog holds no tenant content and no key material: only IDs, token hashes, key IDs and
-- slugs. Shard residency is the truth for ownership; placements and routing keys can be
-- rebuilt from the shards.

CREATE TABLE catalog_meta (
    key        text PRIMARY KEY CHECK (char_length(key) BETWEEN 1 AND 64),
    value      text NOT NULL CHECK (char_length(value) <= 256),
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO catalog_meta (key, value) VALUES ('initialized_by', 'rustdrive 1150_catalog');

CREATE TABLE shards (
    -- Upper-cased into environment names, so no `_` and no upper case.
    id              text PRIMARY KEY CHECK (id ~ '^[a-z][a-z0-9]{0,15}$'),
    state           text NOT NULL DEFAULT 'active'
                        CHECK (state IN ('active', 'draining', 'retired')),
    -- Whether the placement policy may put new tenants here.
    accepts_tenants boolean NOT NULL DEFAULT true,
    -- Relative capacity: the policy compares placements / weight.
    weight          integer NOT NULL DEFAULT 1 CHECK (weight BETWEEN 1 AND 1000000),
    created_at      timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE tenant_placements (
    tenant_id  uuid PRIMARY KEY,
    -- One tenant per organization across every shard (the first request wins). Unbounded like
    -- the shard's `tenants.org_id`: the identity provider decides its length.
    org_id     text NOT NULL UNIQUE CHECK (char_length(org_id) >= 1),
    -- The object-key prefix `t/{short_id}/`, shared by every shard's blob store: two tenants
    -- with one prefix would let one's GC reconciliation delete the other's objects.
    short_id   text NOT NULL UNIQUE CHECK (short_id ~ '^[0-9a-z]{1,32}$'),
    shard_id   text NOT NULL REFERENCES shards (id),
    -- Bumped by every move; tokens of an earlier placement read the primary (T10).
    epoch      bigint NOT NULL DEFAULT 1 CHECK (epoch >= 1),
    state      text NOT NULL DEFAULT 'provisioning'
                   CHECK (state IN ('provisioning', 'active', 'moving')),
    created_at timestamptz NOT NULL DEFAULT now(),
    moved_at   timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- The placement policy counts each shard's tenants.
CREATE INDEX tenant_placements_by_shard ON tenant_placements (shard_id);

-- Every change to a placement wakes the routing caches of every node (T6). The payload is the
-- tenant ID and nothing else; a listener that missed notifications drops its whole cache.
CREATE FUNCTION tenant_placements_notify() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('rustdrive_placements', COALESCE(NEW.tenant_id, OLD.tenant_id)::text);
    RETURN NULL;
END;
$$;

CREATE TRIGGER tenant_placements_notify
    AFTER INSERT OR UPDATE OR DELETE ON tenant_placements
    FOR EACH ROW EXECUTE FUNCTION tenant_placements_notify();

-- Keys that anonymous and credential entry points resolve without knowing the tenant (T7).
-- Creation reserves the key here before the shard commits its row, so the catalog is the
-- uniqueness authority across shards (site slugs in particular).
CREATE TABLE routing_keys (
    kind       text NOT NULL
                   CHECK (kind IN ('share_link', 'file_request', 'access_key', 'site_slug')),
    -- Token hashes as 64 lower-case hex digits; key IDs and slugs as they are.
    key        text NOT NULL CHECK (char_length(key) BETWEEN 1 AND 256),
    tenant_id  uuid NOT NULL REFERENCES tenant_placements (tenant_id),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (kind, key),
    CHECK (kind NOT IN ('share_link', 'file_request') OR key ~ '^[0-9a-f]{64}$')
);

-- Reconciliation and rebuilds walk one tenant's keys.
CREATE INDEX routing_keys_by_tenant ON routing_keys (tenant_id, kind);
