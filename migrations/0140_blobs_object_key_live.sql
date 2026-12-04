-- A shredded blob gives up its dedup locator, so the same content uploaded again becomes a new
-- blob. Convergent content gets the same keyed object key, so only live blobs need unique
-- object keys. A destroyed row may therefore name an object a live blob now uses: anything that
-- deletes objects must skip keys an active blob holds.
DROP INDEX blobs_by_object_key;
CREATE UNIQUE INDEX blobs_by_object_key ON blobs (tenant_id, object_key) WHERE state = 'active';
