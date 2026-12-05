-- Drive slugs: the S3 bucket and WebDAV path segment of a drive (phase 4a, decision C6 of
-- D-4a.6). Unique per tenant, 3 to 63 characters of a-z, 0-9 and -, set at creation and never
-- changed by a rename. `personal` is reserved for the caller's own personal drive; personal
-- drives get `personal-<id>`, which is never a bucket.
--
-- `drive_slug_base` mirrors `rustdrive_domain::DriveSlug::from_name` (a test compares the two);
-- `drive_slug_free` adds `-2`, `-3`, ... on a collision like `DriveSlug::first_free`. The use
-- cases assign slugs themselves; the trigger only fills rows inserted without one (raw inserts
-- in tests and tools), and the backfill below uses the same functions.

ALTER TABLE drives ADD COLUMN slug text;

CREATE UNIQUE INDEX drives_slug ON drives (tenant_id, slug);

CREATE FUNCTION drive_slug_base(name text) RETURNS text
LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT CASE
        WHEN length(s) < 3 THEN rtrim('drive-' || s, '-')
        WHEN s LIKE 'personal%' THEN 'shared-' || s
        ELSE s
    END
    FROM (
        SELECT rtrim(left(ltrim(regexp_replace(lower(name), '[^a-z0-9]+', '-', 'g'), '-'), 50), '-')
            AS s
    ) derived
$$;

CREATE FUNCTION drive_slug_free(tenant uuid, base text) RETURNS text
LANGUAGE plpgsql STABLE AS $$
DECLARE
    candidate text := base;
    n integer := 1;
BEGIN
    WHILE EXISTS (SELECT 1 FROM drives WHERE tenant_id = tenant AND slug = candidate) LOOP
        n := n + 1;
        candidate := base || '-' || n;
    END LOOP;
    RETURN candidate;
END
$$;

CREATE FUNCTION drive_slug_default() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.slug IS NULL THEN
        NEW.slug := CASE NEW.kind
            WHEN 'personal' THEN 'personal-' || replace(NEW.id::text, '-', '')
            ELSE drive_slug_free(NEW.tenant_id, drive_slug_base(NEW.name))
        END;
    END IF;
    RETURN NEW;
END
$$;

-- Backfill in creation order, so the oldest drive keeps the plain slug.
DO $$
DECLARE
    d record;
BEGIN
    FOR d IN SELECT tenant_id, id, kind, name FROM drives ORDER BY tenant_id, created_at, id LOOP
        UPDATE drives
        SET slug = CASE d.kind
            WHEN 'personal' THEN 'personal-' || replace(d.id::text, '-', '')
            ELSE drive_slug_free(d.tenant_id, drive_slug_base(d.name))
        END
        WHERE tenant_id = d.tenant_id AND id = d.id;
    END LOOP;
END
$$;

ALTER TABLE drives
    ALTER COLUMN slug SET NOT NULL,
    ADD CONSTRAINT drives_slug_format
        CHECK (slug ~ '^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$' AND slug <> 'personal');

CREATE TRIGGER drives_slug_default BEFORE INSERT ON drives
    FOR EACH ROW EXECUTE FUNCTION drive_slug_default();
