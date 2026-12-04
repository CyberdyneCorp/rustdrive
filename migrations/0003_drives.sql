-- Drives and shared-drive membership. root_id gets its foreign key in 0005, once nodes exist.
CREATE TABLE drives (
    tenant_id  uuid NOT NULL REFERENCES tenants (id),
    id         uuid NOT NULL,
    kind       text NOT NULL CHECK (kind IN ('personal', 'shared')),
    -- Owner subject of a personal drive; NULL for shared drives.
    owner_id   text,
    name       text NOT NULL CHECK (length(name) BETWEEN 1 AND 255),
    root_id    uuid NOT NULL,
    created_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    CHECK ((kind = 'personal') = (owner_id IS NOT NULL))
);

-- At most one personal drive per user and tenant, so lazy provisioning is race-free.
CREATE UNIQUE INDEX drives_one_personal ON drives (tenant_id, owner_id) WHERE kind = 'personal';

-- Interim authorization source (design D5); seeds the ReBAC relations in phase 2.
CREATE TABLE drive_members (
    tenant_id  uuid NOT NULL,
    drive_id   uuid NOT NULL,
    subject_id text NOT NULL,
    role       text NOT NULL CHECK (role IN ('member', 'organizer')),
    added_by   text NOT NULL,
    added_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, drive_id, subject_id),
    FOREIGN KEY (tenant_id, drive_id) REFERENCES drives (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX drive_members_by_subject ON drive_members (tenant_id, subject_id);
