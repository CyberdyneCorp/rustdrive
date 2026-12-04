# Sharing and groups

Users share files and folders with other users of their tenant, with groups, and with the whole organization. Tenant admins manage the groups. The rules live in `crates/application/src/usecases/sharing/`, the routes in `crates/interfaces/http/src/routes/{permissions,shared_with_me,admin_groups}.rs`, and the tables in migrations `0300_groups.sql`, `0301_permissions.sql`, `0400_tenant_users.sql` and `0401_share_index_comment.sql` (which corrects 0301's description of `share_index`). Errors are `application/problem+json` ([conventions.md](conventions.md)).

Sharing needs `authz.backend = "pyloros"`: the ReBAC graph decides who can read what ([../authz.md](../authz.md)). With the interim `postgres` backend, grants are stored but give no access.

## Endpoints

| Request | Scope | Needs on the node | Answer |
|---|---|---|---|
| `GET /v1/files/{fileId}/permissions` | `rustdrive:read` | `read` | `{"permissions": [...], "nextPageToken"}` |
| `POST /v1/files/{fileId}/permissions` | `rustdrive:write` | `manage` | 201 and the grant |
| `PATCH /v1/files/{fileId}/permissions/{permissionId}` | `rustdrive:write` | `manage` | the changed grant |
| `DELETE /v1/files/{fileId}/permissions/{permissionId}` | `rustdrive:write` | `manage` | 204 |
| `POST /v1/files/{fileId}/transfer-ownership` | `rustdrive:write` | `manage`, personal drive | the new owner's grant |
| `GET /v1/shared-with-me` | `rustdrive:read` | | `{"items": [...], "truncated", "nextPageToken"}` |
| `GET /v1/admin/groups` | `rustdrive:admin` | | `{"groups": [...], "nextPageToken"}` |
| `POST /v1/admin/groups` | `rustdrive:admin` | | 201 and the group |
| `DELETE /v1/admin/groups/{groupId}` | `rustdrive:admin` | | 204 |
| `GET /v1/admin/groups/{groupId}/members` | `rustdrive:admin` | | `{"members": [...], "nextPageToken"}` |
| `PUT /v1/admin/groups/{groupId}/members/{subject}` | `rustdrive:admin` | | the member (idempotent) |
| `DELETE /v1/admin/groups/{groupId}/members/{subject}` | `rustdrive:admin` | | 204 |

A node the caller cannot read is 404; one they can read but not manage is 403 `forbidden` (decision A15). The group endpoints also need the `drive.admin.groups` permission, which tenant admins hold (403 `forbidden` otherwise). Every denial is an audited `authz.denied` event.

## Grants

A grant gives one subject one role on one node, and on everything below it:

```json
{
  "id": "0190a5e0-...",
  "subject": {"type": "group", "id": "0190a5e0-..."},
  "role": "editor",
  "grantedBy": "user-123",
  "grantedAt": "2026-12-04T12:00:00Z"
}
```

| Subject type | `id` | Roles |
|---|---|---|
| `user` | the identity-provider subject of a user who signed in to the tenant at least once | `viewer`, `commenter`, `editor`, `owner` |
| `group` | the group's UUID | `viewer`, `editor` |
| `org` | the tenant's organization ID | `viewer` |

- **Who can be named.** A user who never signed in to the tenant, another tenant's group, another organization, or a group ID that is not a UUID is 422 `invalid_subject`. Rustdrive records each user on their first request to a tenant (the `tenant_users` table), so share with a colleague after they have signed in once. A role the subject type cannot hold is 422 `invalid_role_for_subject`.
- **One grant per subject and node.** Granting again is 409 `conflict`; change the role with `PATCH` instead.
- **Inherited grants.** The listing shows the node's own grants first, then those of each ancestor folder from the nearest up, each with `inheritedFrom` (the folder's ID). Changing or revoking an inherited grant here is 409 `conflict`; do it on that folder.
- **Owners.** The owner of a personal drive owns every node in it through the drive and always keeps `manage`; `owner` grants make further owners.
- **Last owner.** In a personal drive, a node's only `owner` grant cannot be downgraded or revoked (409 `last_owner`) except by the drive's owner, who still owns the node through the drive. Shared drives have no such rule; their organizers manage everything.
- **In force on return.** A grant, a role change and a revocation reach Pyloros before the request answers. If Pyloros does not confirm the write within `authz.pyloros.write_timeout_ms`, the change is undone and the request answers 503 `unavailable` (design D-2.4). A change queued behind an older, still undelivered change to the same node waits for it, at most `2 × authz.pyloros.write_timeout_ms + 5 s`, and is otherwise undone with 503 too. Repeat it once Pyloros is back.

### Ownership transfer

`POST /v1/files/{fileId}/transfer-ownership` with `{"newOwner": "<subject>", "previousOwnerRole": "viewer"}` gives `newOwner` (a user of the tenant) an `owner` grant on the node. The caller's own grant becomes `previousOwnerRole` (default `editor`). A kept role of `owner`, a node of a shared drive and a transfer to yourself are 400 `invalid_request`; a new owner who is not a user of the tenant is 422 `invalid_subject`. A caller who owned the node by a grant (in someone else's drive) so drops to that role. The personal drive's owner cannot: they keep managing everything in the drive, as its organizer, so their transfer adds an owner. A side of the transfer that already holds its role is left alone and records no event.

## Shared with me

`GET /v1/shared-with-me` lists the nodes shared with the caller, with one of their groups, or with the organization, newest share first:

```json
{
  "items": [
    {
      "file": {"id": "0190a5e0-...", "name": "Plans", "kind": "folder", "...": "..."},
      "role": "viewer",
      "via": "group",
      "sharedBy": "user-123",
      "sharedAt": "2026-12-04T12:00:00Z"
    }
  ],
  "truncated": false,
  "nextPageToken": "..."
}
```

The listing reads the `share_index` rows of the caller's subjects (the caller, each group they belong to, the organization), and confirms each page with the graph in bulk checks, so a share revoked a moment ago, or a node trashed since, never shows up. It never uses `lookup_resources`. The caller's own drive is left out. One request reads at most 10,000 candidate rows; past that it answers what it found with `truncated: true` and a `nextPageToken` to continue. A node shared with the caller through two subjects shows up once per page; a later page may show it again.

## Groups

```json
{"id": "0190a5e0-...", "name": "Finance", "memberCount": 3, "createdBy": "admin-1", "createdAt": "..."}
```

- Names are 1 to 255 characters with no control characters or surrounding spaces (400 otherwise), unique within the tenant, compared case-insensitively (409 `conflict`).
- Members are users of the tenant (422 `invalid_subject` otherwise). Adding a member again changes nothing; removing a non-member is 404.
- Deleting a group removes its memberships and revokes every grant made to it, each recorded as `permission.removed` with `"reason": "group_deleted"`.
- Membership changes reach the graph like grants: in force on return, or undone and 503.

Rustdrive owns its groups: tokens carry no group claims, and Pyloros learns the memberships from Rustdrive.

## Events and audit

| Change | Event | In the change feed |
|---|---|---|
| Grant, role change | `permission.added` (`previous_role` on a change, `transfer: true` on a transfer) | to readers of the node |
| Revocation | `permission.removed` | to readers of the node |
| Group created, deleted | `group.created`, `group.deleted` | no |
| Member added, removed | `group.member_added`, `group.member_removed` | no |

Each is always audited ([../audit.md](../audit.md)). A change undone after a failed delivery is recorded too, by an event of the inverse kind with `"reason": "compensated"`.
