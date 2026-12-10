-- Tenant moves (phase 8, decision T16): what the mover needs beyond 1151's row.
--
--   from_epoch          the tenant's placement epoch on the source; the destination holds it
--                       at from_epoch + 1 after cut-over
--   force               started with `--force`: the fenced-time budget does not apply
--   abort_requested_at  an abort was asked for (by `rustdrive admin tenant move-abort` or a
--                       failed step); the lease holder carries it out next. Only before
--                       `cutting_over`, which the mover never enters with an abort pending
--   step_started_at     when the current step began (step durations, the stuck-move alert)
--   run_after           not claimable before this time: `cleanup_pending` waits here for
--                       `move.source_retention_hours`
--
-- Duration: metadata-only column additions on a table of a few rows; milliseconds.
ALTER TABLE tenant_moves
    ADD COLUMN from_epoch bigint NOT NULL DEFAULT 1 CHECK (from_epoch >= 1),
    ADD COLUMN force boolean NOT NULL DEFAULT false,
    ADD COLUMN abort_requested_at timestamptz,
    ADD COLUMN step_started_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN run_after timestamptz,
    ADD CONSTRAINT tenant_moves_abort_before_cut_over CHECK (
        abort_requested_at IS NULL
        OR step IN ('planned', 'preparing', 'fencing', 'draining', 'copying', 'verifying', 'aborted')
    );

-- A tenant's moves, newest first (`move-status`).
CREATE INDEX tenant_moves_by_tenant ON tenant_moves (tenant_id, started_at DESC);
