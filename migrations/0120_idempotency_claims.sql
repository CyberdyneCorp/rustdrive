-- Idempotency-Key claims and replayed headers (W2-CONV).
-- A request reserves its key with a pending row before the handler runs, so a concurrent retry
-- waits instead of repeating the effect; the row is filled in with the response afterwards.
-- `expires_at` of a pending row is its lease: a crashed request frees the key when it lapses.
ALTER TABLE idempotency_keys
    ADD COLUMN pending boolean NOT NULL DEFAULT false,
    ADD COLUMN headers jsonb NOT NULL DEFAULT '[]'::jsonb,
    ADD CONSTRAINT idempotency_keys_pending_empty
        CHECK (NOT pending OR (status = 0 AND octet_length(body) = 0));
