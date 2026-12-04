# Authorization

How Rustdrive decides what a caller may do in phase 1, and what replaces it in phase 2.

Every request passes three checks, in this order:

1. **Scope** of the access token (`rustdrive:read`, `rustdrive:write`, `rustdrive:admin`). A missing scope is 403 `insufficient_scope`. Routes declare their scope in the handler signature (`RequireScope<Write>`).
2. **Product permission**, for the few operations that need one. Effective permissions are the static role → permission table united with the token's `org_permissions` claim (decision A4).
3. **Access to the drive or node**, answered by the `AuthzPort`.

## Tenants

A tenant is one Pyloros organization. The request's tenant is the token's primary organization (`org.id`), or the organization named by `X-Rustdrive-Tenant` if the token lists it in `orgs`.

Tenants are created lazily: the first request of an organization creates the tenant, its first key-encryption key (KEK) and three tenant secrets (convergence, locator and object key; decision A8). The KMS generates them, and only their KMS-wrapped forms are stored. The first request of a user who holds the `admin` or `member` role also creates that user's personal drive. Guests get no personal drive (decision A12). Ten concurrent first requests still create exactly one tenant and one personal drive. The database's unique indexes decide the race, and the losing requests use the winner's rows.

Every query of the `AuthzPort` and of every repository is scoped to the caller's tenant. Another tenant's IDs therefore behave exactly like IDs that do not exist.

## Product permissions

| Permission | Allows | `admin` | `member` | `guest` |
| --- | --- | :-: | :-: | :-: |
| `drive.create_shared` | Create shared drives | yes | yes | no |
| `drive.admin.audit` | Read, export and verify the audit log | yes | no | no |
| `drive.admin.keys` | Rotate and shred keys | yes | no | no |
| `drive.admin.jobs` | List and requeue background jobs | yes | no | no |
| `drive.admin.groups` | Create and delete groups and change their members (`/v1/admin/groups`, phase 2) | yes | no | no |

A token's `org_permissions` can grant any of them on top of the table.

## Phase 1 access rule (interim)

Access levels are ordered: `read < comment < write < manage` (`comment` comes with phase-2 sharing; the interim rule never grants it). The interim `AuthzPort` (`crates/adapters/postgres/src/authz.rs`) derives them from drive ownership and membership only:

| Caller | Access to the drive and every node in it |
| --- | --- |
| Owner of a personal drive | `manage` |
| Organizer of a shared drive (`drive_members.role = organizer`) | `manage` |
| Member of a shared drive (`drive_members.role = member`) | `write` |
| Anyone else, including every user of another tenant | none |

What each level allows:

- `read`: get and list files, folders, versions and members; download.
- `write`: create, upload, rename, move, copy, trash and restore.
- `manage`: everything in `write`, plus renaming a shared drive, managing its members, deleting permanently and setting the confidential flag.

Shared drives:

- A caller with `drive.create_shared` creates a shared drive and becomes its first organizer.
- Organizers add members, change their role and remove them.
- A shared drive always keeps at least one organizer. Removing or demoting the last one is 409 `conflict`.
- Personal drives have no members and cannot be renamed (400 `invalid_request`).
- Renaming a shared drive changes the drive's name only. Its root folder keeps the name it got when the drive was created, because drive roots cannot be renamed. Clients show the drive's name.

Use cases ask the `AuthzPort` through `usecases::access`, so phase 2 replaces only the adapter. There is one exception. A membership change or shared-drive rename locks the drive row (`SELECT ... FOR UPDATE`), and then re-reads the caller's own role in `drive_members` under that lock. The `AuthzPort` check before the lock reads outside the transaction, so a concurrent demotion can commit between the check and the lock. Every membership change takes the same lock, so the re-read role is current until commit. A caller who lost the organizer role in the meantime gets 403. A caller who was removed gets 404. Both get an `authz.denied` event.

## Denials: 404 or 403

Decision A15 decides which status a denial gets:

- A caller who **cannot read** the target gets **404 `not_found`**, the same answer as for a target that does not exist. Rustdrive never confirms that someone else's file, drive or tenant exists.
- A caller who **can read** the target but lacks the needed access or permission gets **403 `forbidden`**.

Every denial also writes an `authz.denied` event (decision A5), whether it is a 404, a 403 or a missing product permission:

- The event is recorded in the caller's own resolved tenant, even when the probed ID belongs to another tenant. The target is a payload field (`target_kind`, `target`, `needed`) and never a foreign key, so the event records nothing about the other tenant.
- Node and drive denials also carry `outcome: denied` and, where the use case names it, the attempted `operation` (a download records `file.download`). They never carry file content or names.
- It is flagged `audited`, so the audit writer appends it to the tenant's hash chain.
- It is hidden from the change feed.

A missing scope is rejected before any access check and writes no event.

## Tenant isolation sweep

`crates/client/tests/tenant_isolation/` proves the rules above for every endpoint, through the Rust client against the real `/v1` router:

- **Setup.** Tenant A gets a personal and a shared drive, a folder, a file with three versions, a trashed file, an open tus session, a change cursor, a page token, an idempotency key, a key rotation, a dead job and a chained audit log.
- **Callers.** Two outsiders call every operation of `openapi/rustdrive.json` with A's IDs, alone and mixed with IDs of their own (moving, copying or versioning their own file into A's tree, adding themselves to A's drive):
  - an admin of tenant B whose subject is also `alice`, like A's owner;
  - `mallory`, a member of tenant A with no access to Alice's drives.
- **Expected answers.**
  - Addressed operations answer 404 `not_found`. Neither outsider can read the target, so A15 never allows a 403 here.
  - Tenant-wide operations (`listDrives`, `startCursor`, the admin endpoints and so on) succeed and carry none of A's IDs, names, content or audit hashes. The tenant-wide reads are also fetched raw, so a field the client's types do not know is checked too.
  - Inputs bound to tenant A are refused with 400 `invalid_request`: A's change cursor from another tenant, and A's ID as the tenant confirmation of `shredKeys`. Within tenant A, `mallory` may read the feed from Alice's cursor, but sees none of Alice's changes. A's page token is refused with 400 or ignored.
  - A caller without the `rustdrive:admin` scope gets 403 `insufficient_scope` on the admin endpoints before any lookup.
- **Routing check.** Every call is replayed without a token and must get 401. Authentication runs in the routes, after the router's 404 fallback for unknown paths. So a 401 proves the call reached its route, and a 404 in the sweep is the route's answer, not a client method with a wrong path.
- **Afterwards.** A snapshot of A's data must be unchanged.

The list of operations is read from the OpenAPI document, so a new endpoint without a sweep case fails the test. The sweep runs on the in-memory fakes, and on the PostgreSQL repositories and authorization when `RUSTDRIVE_TEST_DATABASE_URL` is set. It creates a database for the run and drops it afterwards. Set `RUSTDRIVE_REQUIRE_DATABASE=1` to fail instead of skipping when the URL is missing. CI sets it.

## Phase 2: Pyloros ReBAC

Phase 2 replaces the interim adapter with a Pyloros ReBAC adapter behind the same `AuthzPort` trait (`node_access`, `nodes_access`, `drive_access`, `readable_drives`):

- Drives, folders and files become ReBAC objects. Access follows relations: owner, organizer, editor, viewer, and grants inherited down the folder chain, including group and organization grants.
- Sharing individual files and folders with users, groups and links becomes possible. Phase 1 has no per-node sharing.
- `drive_members` seeds the initial relations: owners and organizers become `manage`, members become `write`.
- Pyloros checks stop at 16 hops. The folder tree is therefore capped at 14 levels from phase 1 on (`drive.max_depth`), which leaves room for the drive and group hops.
- The 404/403 rule, the denial events and tenant scoping stay the same. Use cases and interfaces do not change.

`RebacAuthz` (`crates/application/src/authz/rebac_authz.rs`) is that adapter's `AuthzPort`. `authz.backend` picks it (`pyloros`) or the interim rule (`postgres`, the default until the phase-2 exit gate). It asks the ReBAC port in bulk checks:

| Question | Checks |
| --- | --- |
| One node | One bulk check of `read`, `comment`, `write` and `manage`; the highest allowed is the access |
| Many nodes (listings) | Each parent of two or more of the nodes is checked first. A node holds at least its parent's level through its `parent` relation, so only higher levels are checked, and none below a folder the caller manages. Then bulk checks of up to 100 items |
| A drive | The drive and its root folder in one bulk check. The drive's level is raised by the root folder's up to `write`, so a shared-drive member (`drive#member` plus an `editor` grant on the root folder) keeps `write`. `manage` comes only from the drive, and a root-folder grant alone opens no drive |
| Readable drives | Candidates from `drive_members` and personal-drive ownership, each confirmed as above; never `lookup_resources` |

An undetermined decision or an unreachable Pyloros is 503 `unavailable`, never a denial: no `authz.denied` event is written. Objects of another tenant answer "no access" without a call.

The relationships that express phase-1 access are in `authz/relationships.rs`: a personal drive's owner and a shared drive's organizers are `drive#organizer`; a member is `drive#member` plus an `editor` grant on the root folder; every node has a `parent` relation to its folder, and a root folder to its drive. The outbox and `rebac_backfill` write exactly these.

The phase-1 use-case and API suites run over `RebacAuthz` too: with `RUSTDRIVE_TEST_AUTHZ=rebac`, `FakeWorld` wires `RebacAuthz` over `MirroredRebac`, an in-memory graph computed from those relationships for the fake database's drives, members and nodes. CI runs it as the `test-rebac-authz` job ([ci.md](ci.md)).
