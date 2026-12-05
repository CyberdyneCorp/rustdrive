-- The users of each tenant: every subject that signed in to it (the member directory of
-- design D-2.1). Grants, group memberships and ownership transfers name only these users, so a
-- subject of another tenant is refused (422 invalid_subject) before anything reaches the
-- ReBAC graph. The tenant resolver inserts a row on a caller's first request.
CREATE TABLE tenant_users (
    tenant_id  uuid NOT NULL REFERENCES tenants (id),
    subject_id text NOT NULL CHECK (length(subject_id) >= 1),
    first_seen timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, subject_id)
);
