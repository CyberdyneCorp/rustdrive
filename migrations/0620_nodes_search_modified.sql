-- Search (task 6.6): results come newest change first by default (`ORDER BY n.updated_at DESC,
-- n.id DESC LIMIT batch`). Without an index in that order PostgreSQL reads every match in the
-- caller's scope and sorts it; with this one it walks the tenant's nodes backwards and stops
-- after the batch. The predicate is what every search applies (no drive root, nothing
-- quarantined), so the planner can use the index for any filter. On a 1,000,000-node tenant it
-- takes a broad first batch from about 80 ms to under 1 ms (crates/bin/rustdrive/tests/
-- search_perf.rs). Other orders sort their matches.
CREATE INDEX nodes_search_modified ON nodes (tenant_id, updated_at, id)
    WHERE parent_id IS NOT NULL AND NOT quarantined;
