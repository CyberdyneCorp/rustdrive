-- Blob GC holds (phase 7, streams.md S11). The `blob.gc` claim asks, per tenant and page of
-- candidates, which of them a phase-6 copy still needs: every site snapshot file (indexed by
-- 0904's `site_snapshot_files_by_blob`), a pin still being made and an archive still pending.
-- Pins and archives in those states are few, so partial indexes keep the lookups cheap.
CREATE INDEX ipfs_pins_pinning_blob ON ipfs_pins (tenant_id, blob_id) WHERE state = 'pinning';
CREATE INDEX arweave_archives_pending_blob ON arweave_archives (tenant_id, blob_id)
    WHERE state = 'pending';

-- `rustdrive_gc_revived_total`: each pass counts the revivals since the previous one. Only
-- revived blobs carry a stamp.
CREATE INDEX blobs_gc_revived ON blobs (gc_revived_at) WHERE gc_revived_at IS NOT NULL;
