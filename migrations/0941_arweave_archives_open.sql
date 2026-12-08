-- Archives still waiting for their upload or confirmation (phase 6, decision C10), oldest
-- first: the `arweave.reconcile` singleton scans them for ones whose job died.
CREATE INDEX arweave_archives_open
    ON arweave_archives (updated_at)
    WHERE state IN ('pending', 'submitted');
