-- Phase 0 baseline. Later phases add the drive schema (see docs/architecture.md, Data model).
-- ltree: subtree queries on the folder tree (phase 1). pgcrypto: gen_random_uuid() and digests.
CREATE EXTENSION IF NOT EXISTS ltree;
CREATE EXTENSION IF NOT EXISTS pgcrypto;

-- Facts about this database that are not migrations, e.g. when it was first initialized.
CREATE TABLE schema_meta (
    key        text PRIMARY KEY,
    value      text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO schema_meta (key, value) VALUES ('initialized_by', 'rustdrive 0001_init');
