-- Catalog grants (phase 8, decision T2; the role model of 0100_audit_roles.sql, docs/audit.md).
--
-- API and worker nodes reach the catalog as a member of `rustdrive_api`, like a shard. 0100
-- grants that role schema `public` only, and a catalog on its own server may not have the role
-- at all, so this migration creates it when missing and grants it schema `rustdrive_catalog`.
-- Roles are cluster-wide; a migration user without CREATEROLE needs the role created beforehand.
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'rustdrive_api') THEN
        CREATE ROLE rustdrive_api NOLOGIN;
    END IF;
EXCEPTION WHEN duplicate_object OR unique_violation THEN
    -- Another database of the same cluster created it concurrently.
    NULL;
END
$$;

-- Every catalog table, including those later catalog migrations create.
GRANT USAGE ON SCHEMA rustdrive_catalog TO rustdrive_api;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA rustdrive_catalog TO rustdrive_api;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA rustdrive_catalog TO rustdrive_api;
ALTER DEFAULT PRIVILEGES IN SCHEMA rustdrive_catalog
    GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO rustdrive_api;
ALTER DEFAULT PRIVILEGES IN SCHEMA rustdrive_catalog
    GRANT USAGE, SELECT ON SEQUENCES TO rustdrive_api;
-- The `catalog` readiness probe reads the migration history; only the migration user changes it.
REVOKE INSERT, UPDATE, DELETE ON rustdrive_catalog._sqlx_migrations FROM rustdrive_api;
