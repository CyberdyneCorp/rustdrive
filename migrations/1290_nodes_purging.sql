-- Phase 9 (online tenant move, decision L16, task 8.5): large deletes run in parts.
--
-- A permanent delete, an empty-trash or the retention purge removes a large subtree in bounded
-- parts, one gated transaction each, so no transaction holds the tenant gate for as long as
-- the whole delete runs and an online move's fence gets the gate between two parts. The first
-- part that does not finish the subtree marks its top `purging`: restoring it (or the item it
-- was trashed with) is then refused, so no half-deleted tree comes back, and the
-- `trash.purge` singleton finishes it after a crash whatever its age. 1291 indexes the column.
--
-- Duration: a column with a constant default, which rewrites no row. `ALTER TABLE` takes an
-- ACCESS EXCLUSIVE lock on `nodes`: like 1121, a lock not granted within 10 s fails the
-- migration instead of queueing every request behind it.
SET LOCAL lock_timeout = '10s';

ALTER TABLE nodes ADD COLUMN purging boolean NOT NULL DEFAULT false;
