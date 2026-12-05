-- Search (task 6.5): `name ~ "..."` compiles to `n.name ILIKE '%...%'`, which a trigram index
-- answers without scanning the tenant's nodes. pg_trgm is created by 0500. The search SQL scopes
-- by tenant and drive besides; a trigram GIN index cannot lead with tenant_id.
CREATE INDEX nodes_name_trgm ON nodes USING gin (name gin_trgm_ops);
