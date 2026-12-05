-- Phase 3 (decision C1). pg_trgm: substring search on node names (`name ~ "..."`); W2-QUERY adds
-- the trigram index in its reserved range (0600-0619).
CREATE EXTENSION IF NOT EXISTS pg_trgm;
