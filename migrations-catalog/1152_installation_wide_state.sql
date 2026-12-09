-- Installation-wide state that moves from the shards to the catalog (phase 8, decision T3).
-- Both tables keep the shard definitions (0420, 0900) so the code that reads them moves over
-- unchanged. The shard copies stay unused until phase 9 drops them (expand, then contract).

-- Rate limits on anonymous actions: the keys are client addresses and link IDs, known before
-- (or without) a tenant, so they cannot live on a tenant's shard.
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

-- Worker IPFS heartbeats: the "one sidecar worker" rule is installation-wide (phase 6 C7).
CREATE TABLE ipfs_worker_heartbeats (
    node_id  text PRIMARY KEY CHECK (char_length(node_id) BETWEEN 1 AND 128),
    mode     text NOT NULL CHECK (mode IN ('off', 'sidecar', 'cluster')),
    endpoint text CHECK (char_length(endpoint) <= 2048),
    seen_at  timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX ipfs_worker_heartbeats_seen ON ipfs_worker_heartbeats (seen_at);
