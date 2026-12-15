-- Quotas and usage metering (decision Q9, migration plan): one zero `tenant_usage` row and one
-- fallback `tenant_quotas` row per existing tenant.
--
-- The counters start at zero with `reconciled_at` NULL and the plan cache with no plan, no
-- limit and `synced_at` NULL: nothing is refused and no level event is written until the
-- reconcile has recomputed the tenant's counters from its versions and upload sessions, and
-- the plan sync has resolved its plan. Tenants created from this release get both rows in
-- their creation transaction.
--
-- Duration: one row per tenant in each of two new tables; milliseconds to seconds. Reads
-- `tenants` under ACCESS SHARE only; a lock not granted within 10 s fails the migration.
SET LOCAL lock_timeout = '10s';

INSERT INTO tenant_usage (tenant_id)
SELECT id FROM tenants
ON CONFLICT (tenant_id) DO NOTHING;

INSERT INTO tenant_quotas (tenant_id)
SELECT id FROM tenants
ON CONFLICT (tenant_id) DO NOTHING;
