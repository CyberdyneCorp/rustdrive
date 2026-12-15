-- Quotas and usage metering (decision Q4): the plan an operator recorded for a tenant in the
-- `operator` plan-source mode (`rustdrive admin quota plan`).
--
-- The plan sync reads it as the tenant's one entitlement and resolves it like a Pyloros one:
-- `plan` is the resolved plan (the fallback once the recorded plan expired, or when it is not
-- in the plan table), so the recorded name and expiry need columns of their own. NULL: no plan
-- recorded.
--
-- Duration: four nullable columns on a table of one row per tenant, catalog changes only;
-- milliseconds. A lock not granted within 10 s fails the migration (run it again).
SET LOCAL lock_timeout = '10s';

ALTER TABLE tenant_quotas
    ADD COLUMN operator_plan            text CHECK (operator_plan ~ '^[a-z0-9][a-z0-9_.-]{0,63}$'),
    ADD COLUMN operator_plan_expires_at timestamptz,
    ADD COLUMN operator_plan_by         text,
    ADD COLUMN operator_plan_at         timestamptz;
