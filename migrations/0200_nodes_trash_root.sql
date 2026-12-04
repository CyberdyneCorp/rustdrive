-- Restoring clears the trash state of every node trashed together with a root
-- (`trash_root_id = $root`); without this index that is a scan of the tenant's nodes.
CREATE INDEX nodes_by_trash_root ON nodes (tenant_id, trash_root_id) WHERE trash_root_id IS NOT NULL;
