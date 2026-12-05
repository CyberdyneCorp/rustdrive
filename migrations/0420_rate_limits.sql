-- Rate limits on anonymous actions (design D-2.6): wrong share-link passwords per link and
-- client address, opens of unknown or gone tokens per client address, file-request uploads.
-- One fixed window per key, shared by every api node; a node also remembers locally which
-- keys are blocked, so a blocked client stops reaching the database.
--
-- Deployment-wide like the token indexes: the keys are client addresses and link IDs, known
-- before (or without) a tenant.
CREATE TABLE rate_limits (
    -- What is limited, e.g. `link.password`.
    action     text NOT NULL,
    -- For whom: a client address, or a link ID and a client address.
    key        text NOT NULL,
    -- End of the current window; a hit after it starts a new window.
    window_end timestamptz NOT NULL,
    -- Hits in the current window, the first included.
    hits       bigint NOT NULL CHECK (hits > 0),
    PRIMARY KEY (action, key)
);

-- Expired windows are deleted in the background.
CREATE INDEX rate_limits_window_end ON rate_limits (window_end);
