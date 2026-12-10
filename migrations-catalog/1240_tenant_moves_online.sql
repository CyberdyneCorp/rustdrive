-- Phase 9 (online tenant move, decisions L7, L15 and L16): what an online move records beyond
-- 1151's and 1165's columns.
--
--   step            gains the online steps: syncing, catching_up, quiescing, final_sync and
--                   post_verifying, each allowed only for `mode = 'online'`; `copying` stays
--                   the fenced move's
--   replication     the move's replication: object names, the subscription's OID, the
--                   marker positions and the last sync states; online moves only
--   fence_attempts  how many times the move fenced the tenant (an online move unfences and
--                   retries when the fence would outlast `move.online.max_fence_seconds`)
--   verify_mode     `full` (the phase-8 checksum of every table under the fence; always for a
--                   fenced move) or `incremental` (an online move's pass 2)
--
-- The step and abort constraints are swapped in this one migration, so no step is ever
-- refused or admitted in between (streams.md W1-CORE risk).
--
-- Duration: metadata-only column additions and constraint swaps on a table of a few rows; the
-- new checks scan it under an ACCESS EXCLUSIVE lock for milliseconds.
ALTER TABLE tenant_moves
    ADD COLUMN replication jsonb,
    ADD COLUMN fence_attempts integer NOT NULL DEFAULT 0 CHECK (fence_attempts >= 0),
    ADD COLUMN verify_mode text NOT NULL DEFAULT 'full'
        CHECK (verify_mode IN ('incremental', 'full')),
    DROP CONSTRAINT tenant_moves_step_check,
    ADD CONSTRAINT tenant_moves_step_check CHECK (step IN (
        'planned', 'preparing', 'syncing', 'catching_up', 'quiescing', 'fencing', 'draining',
        'copying', 'final_sync', 'verifying', 'cutting_over', 'post_verifying',
        'cleanup_pending', 'done', 'aborted')),
    ADD CONSTRAINT tenant_moves_step_of_mode CHECK (
        CASE mode
            WHEN 'online' THEN step <> 'copying'
            ELSE step NOT IN ('syncing', 'catching_up', 'quiescing', 'final_sync',
                              'post_verifying')
        END),
    ADD CONSTRAINT tenant_moves_online_columns CHECK (
        mode = 'online' OR (replication IS NULL AND verify_mode = 'full')),
    DROP CONSTRAINT tenant_moves_abort_before_cut_over,
    ADD CONSTRAINT tenant_moves_abort_before_cut_over CHECK (
        abort_requested_at IS NULL
        OR step IN ('planned', 'preparing', 'syncing', 'catching_up', 'quiescing', 'fencing',
                    'draining', 'copying', 'final_sync', 'verifying', 'aborted')
    );
