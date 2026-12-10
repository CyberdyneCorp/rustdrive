-- Phase 9 (online tenant move, decision L16): job claims paused before an online move's fence.
--
-- An online move's `quiescing` step sets `claims_paused_at` on the source, then waits until the
-- tenant has no running job, so the drain under the fence does not wait for an IPFS pin, an
-- Arweave upload or a virus scan; the tenant keeps reading, writing and enqueuing meanwhile.
-- The job claim skips a tenant whose claims are paused (W2-SAFETY); cut-over or an abort clears
-- the column. 1121's residency guard leaves the column alone: it only constrains `state`.
--
-- Duration: a nullable column without default (no rewrite). `ALTER TABLE` takes an ACCESS
-- EXCLUSIVE lock on `tenant_residency`, which every tenant transaction reads through the gate
-- (1106): like 1121, a lock not granted within 10 s fails the migration instead of queueing
-- every request behind it.
SET LOCAL lock_timeout = '10s';

ALTER TABLE tenant_residency ADD COLUMN claims_paused_at timestamptz;
