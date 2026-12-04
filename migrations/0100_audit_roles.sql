-- Audit log roles, grants and guards (decision A3, docs/audit.md).
--
-- Two group roles; deployments grant them to their login users:
--   rustdrive_api           API and worker nodes: read and write the drive tables, read the
--                           audit tables, never write them.
--   rustdrive_audit_writer  The audit writer (`database.audit_url`): reads audited events and
--                           appends to the audit tables.
-- Roles are cluster-wide, so they are created only when missing. A migration user without
-- CREATEROLE needs them created beforehand.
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

DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'rustdrive_audit_writer') THEN
        CREATE ROLE rustdrive_audit_writer NOLOGIN;
    END IF;
EXCEPTION WHEN duplicate_object OR unique_violation THEN
    NULL;
END
$$;

-- API role: every table, including those later migrations create, except the audit tables.
GRANT USAGE ON SCHEMA public TO rustdrive_api, rustdrive_audit_writer;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO rustdrive_api;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO rustdrive_api;
ALTER DEFAULT PRIVILEGES IN SCHEMA public
    GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO rustdrive_api;
ALTER DEFAULT PRIVILEGES IN SCHEMA public
    GRANT USAGE, SELECT ON SEQUENCES TO rustdrive_api;
REVOKE ALL ON audit_log, audit_checkpoints FROM PUBLIC, rustdrive_api;
GRANT SELECT ON audit_log, audit_checkpoints TO rustdrive_api;
-- The readiness probe reads the migration history; only the migration user changes it.
REVOKE INSERT, UPDATE, DELETE ON _sqlx_migrations FROM rustdrive_api;

-- Audit writer: read audited events and tenants, append to the chain.
GRANT SELECT ON events, tenants TO rustdrive_audit_writer;
GRANT SELECT, INSERT ON audit_log, audit_checkpoints TO rustdrive_audit_writer;

-- Grants do not bind the table owner or a superuser (a development setup where
-- `database.audit_url` equals `database.url`), so triggers enforce the rules for everyone:
-- only members of rustdrive_audit_writer append, an entry links to its predecessor, and
-- nobody updates, deletes or truncates.
CREATE FUNCTION audit_reject_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% on % is not allowed: the audit log is append-only', TG_OP, TG_TABLE_NAME
        USING ERRCODE = 'insufficient_privilege';
END
$$;

CREATE FUNCTION audit_require_writer() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NOT pg_has_role(current_user, 'rustdrive_audit_writer', 'MEMBER') THEN
        RAISE EXCEPTION 'only rustdrive_audit_writer may append to %', TG_TABLE_NAME
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN NEW;
END
$$;

-- Sequences are contiguous per tenant and each entry links to the previous entry's hash.
CREATE FUNCTION audit_check_link() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    prev bytea;
BEGIN
    IF NEW.seq = 1 THEN
        prev := '\x0000000000000000000000000000000000000000000000000000000000000000';
    ELSE
        SELECT entry_hash INTO prev FROM audit_log
        WHERE tenant_id = NEW.tenant_id AND seq = NEW.seq - 1;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'audit entry % of tenant % does not follow its predecessor',
                NEW.seq, NEW.tenant_id USING ERRCODE = 'check_violation';
        END IF;
    END IF;
    IF NEW.prev_hash IS DISTINCT FROM prev THEN
        RAISE EXCEPTION 'audit entry % of tenant % does not link to the previous hash',
            NEW.seq, NEW.tenant_id USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER audit_log_writer BEFORE INSERT ON audit_log
    FOR EACH ROW EXECUTE FUNCTION audit_require_writer();
CREATE TRIGGER audit_log_link BEFORE INSERT ON audit_log
    FOR EACH ROW EXECUTE FUNCTION audit_check_link();
CREATE TRIGGER audit_log_immutable BEFORE UPDATE OR DELETE ON audit_log
    FOR EACH ROW EXECUTE FUNCTION audit_reject_change();
CREATE TRIGGER audit_log_no_truncate BEFORE TRUNCATE ON audit_log
    FOR EACH STATEMENT EXECUTE FUNCTION audit_reject_change();

CREATE TRIGGER audit_checkpoints_writer BEFORE INSERT ON audit_checkpoints
    FOR EACH ROW EXECUTE FUNCTION audit_require_writer();
CREATE TRIGGER audit_checkpoints_immutable BEFORE UPDATE OR DELETE ON audit_checkpoints
    FOR EACH ROW EXECUTE FUNCTION audit_reject_change();
CREATE TRIGGER audit_checkpoints_no_truncate BEFORE TRUNCATE ON audit_checkpoints
    FOR EACH STATEMENT EXECUTE FUNCTION audit_reject_change();

-- The writer scans audited events in sequence order.
CREATE INDEX events_audited_seq ON events (seq) WHERE audited;
