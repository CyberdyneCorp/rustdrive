-- The upload expiry singleton removes every upload past its expiry, finished ones included
-- (a completed upload's row is kept until then so a client can read its result with HEAD).
-- 0007's index covers only active and committing uploads, so it is replaced.
CREATE INDEX uploads_expiry_all ON uploads (expires_at);
DROP INDEX uploads_expiry;
