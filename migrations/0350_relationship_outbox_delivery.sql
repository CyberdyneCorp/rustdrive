-- Relationship delivery after wave 2 (design D-2.4).
--
-- `failed`: a batch the graph rejected, or one that no longer decodes. It is out of the
-- pending set, so it no longer holds back later changes to its objects; an operator decides
-- whether to re-queue it (docs/authz.md).
ALTER TABLE relationship_outbox DROP CONSTRAINT relationship_outbox_state_check;
ALTER TABLE relationship_outbox ADD CONSTRAINT relationship_outbox_state_check
    CHECK (state IN ('pending', 'delivered', 'cancelled', 'failed'));

-- After a failed attempt the relay leaves the entry alone until `retry_at` (exponential
-- backoff); NULL: due now.
ALTER TABLE relationship_outbox ADD COLUMN retry_at timestamptz;

-- The commit-order rule (`objects && objects` against older pending entries of the tenant)
-- runs on every request-path claim. The pending set can be large (a backfill, or entries
-- enqueued before Pyloros was configured), so the overlap is answered from an index.
-- `fastupdate = off`: every claim reads the index right after inserts, and a GIN pending list
-- would be scanned linearly until the next vacuum.
CREATE INDEX relationship_outbox_pending_objects ON relationship_outbox USING gin (objects)
    WITH (fastupdate = off) WHERE state = 'pending';

-- The prune singleton deletes delivered and cancelled entries by age; failed ones stay.
DROP INDEX relationship_outbox_done;
CREATE INDEX relationship_outbox_done ON relationship_outbox (created_at)
    WHERE state IN ('delivered', 'cancelled');
