-- Quarantine (decision B9): a file uploaded through a file request stays hidden from listings,
-- the change feed, search and node access until the virus_scan job clears it.
ALTER TABLE nodes ADD COLUMN quarantined boolean NOT NULL DEFAULT false;

-- Few nodes are quarantined at a time; the scan job and the sweep of stale ones read this.
CREATE INDEX nodes_quarantined ON nodes (tenant_id, id) WHERE quarantined;
