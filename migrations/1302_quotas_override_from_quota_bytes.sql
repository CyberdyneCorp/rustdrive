-- Quotas and usage metering (decision Q7): `tenants.quota_bytes` becomes the operator
-- override.
--
-- The column was never set by a use case nor enforced; a value an operator wrote by hand is
-- copied into `tenant_quotas.override_bytes` with its reason, so it now limits the tenant.
-- From this release nothing reads the column; a later contract release drops it
-- (docs/ops/upgrades.md). A tenant whose override is already set keeps it.
--
-- Duration: one update per tenant with a `quota_bytes`; milliseconds. Reads `tenants` under
-- ACCESS SHARE and updates `tenant_quotas`; a lock not granted within 10 s fails the migration
-- instead of queueing requests behind it (run it again).
SET LOCAL lock_timeout = '10s';

UPDATE tenant_quotas q
SET override_bytes  = t.quota_bytes,
    override_reason = 'migrated from tenants.quota_bytes',
    override_by     = 'migration:1302',
    override_at     = now(),
    updated_at      = now()
FROM tenants t
WHERE t.id = q.tenant_id AND t.quota_bytes IS NOT NULL AND q.override_bytes IS NULL;
