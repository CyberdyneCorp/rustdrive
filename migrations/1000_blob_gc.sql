-- Blob GC marking (phase 7, streams.md S8). A blob whose reference count drops to zero is
-- marked as a GC candidate; the `blob.gc` singleton claims candidates past the grace period
-- (state `collecting`, no locator, so dedup can no longer find them), deletes their object
-- under the object-key advisory lock unless an active blob names the same key, then deletes
-- the row. No use case changes: the trigger below does the marking.
ALTER TABLE blobs
    ADD COLUMN gc_candidate_at timestamptz,
    ADD COLUMN gc_revived_at timestamptz;

-- `collecting` joins the states. The DEK rule becomes one-way per state: an active blob has its
-- wrapped DEK and a destroyed one has none, while a collecting blob may have either (it is
-- never read again). A collecting blob never has a locator. The unique object-key index of
-- 0140 still covers active blobs only.
ALTER TABLE blobs DROP CONSTRAINT blobs_state_check;
ALTER TABLE blobs ADD CONSTRAINT blobs_state_check
    CHECK (state IN ('active', 'destroyed', 'collecting'));
ALTER TABLE blobs DROP CONSTRAINT blobs_check;
ALTER TABLE blobs ADD CONSTRAINT blobs_dek_by_state CHECK (
    (state <> 'active' OR wrapped_dek IS NOT NULL)
    AND (state <> 'destroyed' OR wrapped_dek IS NULL)
);
ALTER TABLE blobs ADD CONSTRAINT blobs_collecting_has_no_locator
    CHECK (state <> 'collecting' OR locator IS NULL);

-- Existing unreferenced blobs: their grace period starts now.
UPDATE blobs SET gc_candidate_at = now() WHERE refcount = 0;

-- Marks a blob when its count drops to zero (an earlier mark is kept), clears the mark and
-- stamps the revival when a marked blob gains a reference again (a dedup hit during the grace
-- period), and refuses any new reference to a blob being collected (check_violation, which the
-- adapter reports as `conflict`).
CREATE FUNCTION blobs_gc_mark() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.refcount > OLD.refcount AND OLD.state = 'collecting' THEN
        RAISE EXCEPTION 'blob % is being collected', OLD.id USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.refcount = 0 AND OLD.refcount > 0 THEN
        NEW.gc_candidate_at := COALESCE(OLD.gc_candidate_at, now());
    ELSIF NEW.refcount > 0 AND OLD.refcount = 0 AND OLD.gc_candidate_at IS NOT NULL THEN
        NEW.gc_candidate_at := NULL;
        NEW.gc_revived_at := now();
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER blobs_gc_mark BEFORE UPDATE OF refcount ON blobs
    FOR EACH ROW EXECUTE FUNCTION blobs_gc_mark();

-- The sweep's candidates, oldest mark first, and the rows it is collecting.
CREATE INDEX blobs_gc_candidates ON blobs (gc_candidate_at, id) WHERE refcount = 0;
CREATE INDEX blobs_collecting ON blobs (tenant_id, id) WHERE state = 'collecting';
-- Reconciliation walks a tenant's keys in byte order (the object listing's order) and looks
-- keys up whatever the row's state.
CREATE INDEX blobs_by_key_bytes ON blobs (tenant_id, (object_key COLLATE "C"));
