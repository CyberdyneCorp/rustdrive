-- Phase 9 (online tenant move, decision L21; phase-8 open question 8): the contract step of
-- phase 8's expand. Since phase 8 (decision T3, migration 1152 of the catalog) every node
-- reads and writes the rate-limit windows and the IPFS worker heartbeats in the catalog
-- (`rustdrive_catalog.rate_limits`, `rustdrive_catalog.ipfs_worker_heartbeats`), shared by
-- the nodes of every shard; the shard's copies (0420, 0900) have been unused since. They are
-- dropped with whatever rows they still hold: expired windows and old heartbeats, which
-- nothing reads.
--
-- Release ordering: this migration ships in a release after the one whose code reads these
-- tables only from the catalog, so no pod of a rolling upgrade still writes them
-- (docs/ops/upgrades.md). Like every migration, `rustdrive migrate` refuses it while the shard
-- takes part in an online move (migrate_guard.rs, L9).
--
-- The names are schema-qualified: in a single-database installation the catalog's tables of
-- the same names live in the `rustdrive_catalog` schema of this database and stay.
--
-- Duration: two catalog updates under an ACCESS EXCLUSIVE lock on tables nothing reads; a
-- lock not granted within 2 s fails the migration (run it again).
SET LOCAL lock_timeout = '2s';

DROP TABLE public.rate_limits;
DROP TABLE public.ipfs_worker_heartbeats;
