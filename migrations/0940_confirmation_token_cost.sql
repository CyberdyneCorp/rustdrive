-- The cost a confirmation token previewed (phase 6, decisions C8 and C12).
--
-- An Arweave estimate stores the winston it showed with its token, and the confirmation
-- reserves that amount: the gateway's price may move between the two calls, and the user
-- accepted the previewed figure. NULL for tokens that preview no cost (a Rustdrive or IPFS
-- site publish).
ALTER TABLE confirmation_tokens
    ADD COLUMN cost bigint CHECK (cost IS NULL OR cost >= 0);
