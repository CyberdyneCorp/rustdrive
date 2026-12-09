-- Phase 8 (tenant sharding, decision T5): what this shard owns.
--
-- A shard records each tenant it holds, and only this record decides whether a transaction
-- for the tenant may run here (`rustdrive_enter_tenant`, 1106); the catalog's placement is a
-- routing hint. States:
--
--   importing  a move is copying the tenant in: nobody else may read or write it here
--   active     the tenant lives here
--   fenced     the tenant is leaving: reads proceed, writes are refused (`tenant_moving`)
--   departed   the tenant moved away: its rows wait here, inert, for the departed purge
--
-- `epoch` is the placement epoch this shard holds the tenant at; every tenant starts at 1.
--
-- There is no foreign key to `tenants`: a move sets the destination `importing` before any
-- of the tenant's rows arrive, and a departed tenant keeps its residency row after the purge
-- deleted its `tenants` row.
--
-- Duration: one row per tenant; milliseconds.
CREATE TABLE tenant_residency (
    tenant_id  uuid PRIMARY KEY,
    state      text NOT NULL CHECK (state IN ('importing', 'active', 'fenced', 'departed')),
    epoch      bigint NOT NULL DEFAULT 1 CHECK (epoch >= 1),
    changed_at timestamptz NOT NULL DEFAULT now()
);

-- Every tenant this database holds before phase 8 lives here.
INSERT INTO tenant_residency (tenant_id, state, epoch)
SELECT id, 'active', 1 FROM tenants;

-- A tenant created here is resident here: provisioning (and the previous release, which knows
-- nothing of residency) inserts `tenants` only. A move's copy inserts the `tenants` row after
-- setting the destination `importing`, which this leaves as it is.
CREATE FUNCTION tenant_residency_on_create() RETURNS trigger
LANGUAGE plpgsql SET search_path = public, pg_temp AS $$
BEGIN
    INSERT INTO tenant_residency (tenant_id, state, epoch)
    VALUES (NEW.id, 'active', 1)
    ON CONFLICT (tenant_id) DO NOTHING;
    RETURN NULL;
END
$$;

CREATE TRIGGER tenants_residency AFTER INSERT ON tenants
    FOR EACH ROW EXECUTE FUNCTION tenant_residency_on_create();
