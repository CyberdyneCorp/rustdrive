-- Corrects the description in 0301: share_index holds a row for every direct grant to a user, a
-- group or the organization (design D-2.5), and "shared with me" reads only this table. The
-- ReBAC graph's lookup-resources is never used for it (it is not tenant-scoped).
COMMENT ON TABLE share_index IS
    'Shared-with-me projection: one row per direct grant to a user, a group or the organization, '
    'written with the grant. GET /v1/shared-with-me reads the rows of the caller, their groups and '
    'their organization and confirms them with the ReBAC graph (design D-2.5).';
