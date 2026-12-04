-- A chunk streams under a short lease instead of a row lock held across network I/O, so a
-- slow client never keeps a pooled connection or an open transaction. Only the lease holder
-- may advance the upload's checkpoint (nonce safety, docs/encryption.md).
ALTER TABLE uploads
    ADD COLUMN lease_owner uuid,
    ADD COLUMN lease_until timestamptz,
    ADD CHECK ((lease_owner IS NULL) = (lease_until IS NULL));
