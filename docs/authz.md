# Authorization

How Rustdrive decides what a caller may do in phase 1, and what replaces it in phase 2.

Every request passes three checks, in this order:

1. **Scope** of the access token (`rustdrive:read`, `rustdrive:write`, `rustdrive:admin`). A missing scope is 403 `insufficient_scope`. Routes declare their scope in the handler signature (`RequireScope<Write>`).
2. **Product permission**, for the few operations that need one. Effective permissions are the static role → permission table united with the token's `org_permissions` claim (decision A4).
3. **Access to the drive or node**, answered by the `AuthzPort`.

## Tenants

A tenant is one Pyloros organization. The request's tenant is the token's primary organization (`org.id`), or the organization named by `X-Rustdrive-Tenant` if the token lists it in `orgs`.

Tenants are created lazily: the first request of an organization creates the tenant, its first key-encryption key (KEK) and three tenant secrets (convergence, locator and object key; decision A8). The KMS generates them, and only their KMS-wrapped forms are stored. The first request of a user who holds the `admin` or `member` role also creates that user's personal drive. Guests get no personal drive (decision A12). Ten concurrent first requests still create exactly one tenant and one personal drive. The database's unique indexes decide the race, and the losing requests use the winner's rows. The personal drive is in force in the ReBAC graph when the first request answers: its creation runs to the end (relationships delivered) even if the client disconnects, and a request that finds a drive younger than the outbox claim lease with relationships still pending waits for them (`deliver_in_force`) before it answers, so the owner's first drive listing or S3 `personal` bucket already shows it.

Every query of the `AuthzPort` and of every repository is scoped to the caller's tenant. Another tenant's IDs therefore behave exactly like IDs that do not exist.

## Product permissions

| Permission | Allows | `admin` | `member` | `guest` |
| --- | --- | :-: | :-: | :-: |
| `drive.create_shared` | Create shared drives | yes | yes | no |
| `drive.admin.audit` | Read, export and verify the audit log | yes | no | no |
| `drive.admin.keys` | Rotate and shred keys | yes | no | no |
| `drive.admin.jobs` | List and requeue background jobs | yes | no | no |
| `drive.admin.groups` | Create and delete groups and change their members (`/v1/admin/groups`, phase 2) | yes | no | no |
| `drive.admin.metadata_schemas` | Register metadata schemas (`POST /v1/metadata-schemas`, phase 3) | yes | no | no |
| `drive.webhooks.manage` | Create, update, delete and replay webhook subscriptions (`/v1/webhooks`, phase 5) | yes | no | no |
| `drive.admin.hooks` | Upload, bind and test upload hooks (`/v1/hooks`, `/v1/hook-bindings`, phase 5) | yes | no | no |
| `drive.storage.pin_ipfs` | Pin and unpin a file's encrypted blob on IPFS (`/v1/files/{fileId}/ipfs/pin`, phase 6); also needs `write` access to the file | yes | no | no |
| `drive.storage.arweave_upload` | Archive a file's encrypted blob, or an anchor-only proof, to Arweave, charged to tenant credits (`/v1/files/{fileId}/arweave`, phase 6); also needs `write` access to the file | yes | no | no |
| `drive.site.publish` | Publish, republish and unpublish a folder as a public website, the one way plaintext leaves Rustdrive (`/v1/folders/{folderId}/site`, phase 6); also needs `manage` access to the folder | yes | no | no |
| `drive.admin.quotas` | Set and clear per-user storage caps, refresh the tenant's plan and read every user's usage (the tenant's limit itself is set only by operators) ([quotas.md](quotas.md)); also needs the `rustdrive:admin` scope | yes | no | no |
| `drive.admin.retention` | Read and change retention policies: how long trash and old versions are kept, for the tenant, a drive or a folder. A drive's organizers do not get it, because a policy deletes other people's content; also needs the `rustdrive:admin` scope | yes | no | no |
| `drive.admin.legal_hold` | Place, list and lift legal holds. It gives no access to the held content. It counts only when Pyloros grants it: `setup.py` gives it to the `admin` role, and an operator can move it to a role of its own ([below](#separating-legal-holds-from-administration)); also needs the `rustdrive:admin` scope | by default | no | no |
| `drive.admin.ai` | Consent to AI processing for the organization, or withdraw it: whether file contents may be sent to the operator's model gateway. It gives no access to files; also needs the `rustdrive:admin` scope | yes | no | no |

A token's `org_permissions` can grant any of them on top of the table. A caller without the permission gets **403** `forbidden` and an `authz.denied` event (below).

### Separating legal holds from administration

`drive.admin.legal_hold` is the one permission the `admin` role does not imply in Rustdrive. To take it from administrators, create a role on the `rustdrive-service` client in Pyloros, grant it `drive.admin.legal_hold`, then remove the permission from `admin`. Do not use `member` or `guest`: `setup.py` resets what those grant. Later runs of `setup.py` keep the separation while some other role grants the permission; if no role does, they give it back to `admin`. Roles belong to the client, so the separation applies to every organization of the installation. A change counts from the user's next access token. Access keys and app passwords never carry the permission.

## Install permissions

Install permissions cover the whole installation, not one tenant (tui-console K11). No product role implies one, so the `admin` role above never grants it.

| Permission | Allows | Counted in |
| --- | --- | --- |
| `drive.operator.read` | Read the operator API `/v1/operator/*` ([ops/operator-api.md](ops/operator-api.md)); also needs the `rustdrive:admin` scope | The operator organization (`operator.org_id`) only |

A token carries it in `org_permissions` for the operator organization, whatever tenant the request selects. The same permission granted in any other organization is ignored. With `operator.enabled` off, nobody holds it.

| Caller | Operator API answer |
| --- | --- |
| No token | **401** |
| Token without `rustdrive:admin` | **403** `insufficient_scope` |
| Tenant admin, member or guest; a tenant admin who granted `drive.operator.read` in their own organization; an admin of the operator organization without the permission | **403** `forbidden`, with an `authz.denied` event (`target_kind` `install_permission`) |
| Holder of `drive.operator.read` in the operator organization, with `rustdrive:admin` | **200** (an unknown tenant or move is **404**) |
| A caller whose permission cannot be decided (no role claims in the token, the identity provider unreachable) | **503** with `Retry-After`; never 200 or 403 |
| An authorized operator whose answer cannot be computed (the catalog unreachable) | **503** with `Retry-After`, from the use case after the permission check |

The operator table of `crates/interfaces/http/tests/authz_matrix.rs` checks every operator operation against these rows, through the real `Authenticator`: guest, member and admin of a tenant, a tenant admin holding `drive.operator.read` in their own organization, an admin of the operator organization without it, the operator without `rustdrive:admin`, and the operator. Only the operator gets 200; with the operator API off every caller gets 404. In `cargo test` the callers are identities shaped like Pyloros' tokens; `tests/pyloros/authz_matrix.py` runs the same table on real tokens from live Pyloros ([pyloros.md](pyloros.md#the-operator-permission)). `operator_api.rs` covers 401, the undecided 503 and the `authz.denied` event.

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
- Every denial carries `outcome: denied` and, where the use case names it, the attempted `operation` (a download records `file.download`, a job requeue `jobs.requeue`). A missing product permission has `target_kind: permission` and the permission as `target` and `needed`. Denials never carry file content or names.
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
| Many nodes (listings) | Each parent of two or more of the nodes is checked first. A node holds at least its parent's level through its `parent` relation, so only higher levels are checked, and none below a folder the caller manages. Then bulk checks of up to 25 items |
| A drive | The drive and its root folder in one bulk check. The drive's level is raised by the root folder's up to `write`, so a shared-drive member (`drive#member` plus an `editor` grant on the root folder) keeps `write`. `manage` comes only from the drive, and a root-folder grant alone opens no drive |
| Readable drives | Candidates from `drive_members` and personal-drive ownership, each confirmed as above; never `lookup_resources` |

The items of one question go out in bulk checks of 25, at most 4 at a time, because a bulk check's duration grows with its items ([pyloros.md](pyloros.md#how-long-a-bulk-check-takes)). Every question has one request in flight at a time of its own; the requests beyond that share 8 per shard and node, taken without waiting. If one bulk check fails, or leaves an item undecided, the whole question is 503.

An undetermined decision or an unreachable Pyloros is 503 `unavailable`, never a denial: no `authz.denied` event is written. Objects of another tenant answer "no access" without a call.

The relationships that express phase-1 access are in `authz/relationships.rs`: a personal drive's owner and a shared drive's organizers are `drive#organizer`; a member is `drive#member` plus an `editor` grant on the root folder; every node has a `parent` relation to its folder, and a root folder to its drive. The outbox and `rebac_backfill` write exactly these.

### What each operation needs

| Operation | Needs |
| --- | --- |
| Get, list versions, download (any version) | `read` on the node |
| Rename, describe, upload a new version, update or restore a version, trash, restore | `write` on the node (a new file: on its folder) |
| Star | `read` on the node |
| Set the confidential flag, delete a version | `manage` on the node |
| Move | `write` on the node, on its current folder and on the destination folder. A destination the caller cannot read is 404; their own current folder, even unreadable, is 403. A node moved by someone else while the request was checked answers 409 `conflict` |
| Copy | `read` on the source, `write` on the destination folder |
| Delete for good, empty the trash | `manage` on the node (the trash: on the drive) |

A quarantined node (decision B9) has no access on any read path, under both backends: it is missing from listings, the change feed, get, download and version reads until it is released.

### Listings

`GET /v1/files?parentId=...` asks the graph once for the folder:

- **Folder readable.** Every child is readable through its `parent` relation, so the page is read as is, with no check per child.
- **Folder not readable** (the caller holds grants on some of its children only). Without read on the folder, a child is readable only through a direct grant on it, so the candidates are the children with a `share_index` row of the caller, of any group or of the organization (`TreeRepo::shared_children`, driven by the share index: the cost follows the grants, not the size of the folder). They are read 100 at a time in the listing's order, each batch checked in bulk (one `read` item per child, 25 per bulk check), and the unreadable ones dropped until the page is full, the candidates end, or 1,000 candidates were checked in this request. The next page token is the position of the last child checked, taken from that child's own sort key, so a child is never skipped or listed twice, even when children before it are added or removed or its grant changes between pages. A page can hold fewer than `pageSize` children, even none, while a `nextPageToken` follows. A first page with no readable child answers 404 (decision A15): a caller with no grant in the folder gets it at once, whatever the folder's size. A caller whose readable children all come after the first 1,000 candidates of a folder they cannot read also gets 404 on the first page, and finds them in `GET /v1/shared-with-me`.

`crates/bin/rustdrive/tests/listing_perf.rs` (task 3.7) lists a folder of 1,000 children 100 per page over PostgreSQL and `RebacAuthz`, as its owner and as a caller holding grants on every other child; the spec's budget is 150 ms per page at the 99th percentile. In CI the graph answers instantly, so the test measures Rustdrive's own share and asserts the budget for both callers, over at least 200 pages each so that one pause of the machine does not decide the 99th percentile, and that the filter sends one bulk check per 25 candidates (never one check per child). On a live Pyloros v0.1.0 on the same host the owner's pages stay around 10 ms; a grantee's pages take 12-15 ms at the median and about 30 ms at the 99th percentile, the cold ones being the slowest. The live run reports those numbers and asserts only the owner's budget.

### Authorization matrix

`crates/interfaces/http/tests/authz_matrix.rs` (task 3.1) calls every operation of `openapi/rustdrive.json` as each role and checks the status: node roles (drive owner, owner, editor, commenter, viewer, stranger), drive roles (organizer, member, viewer of one folder, stranger) and product roles (admin, member, guest). A target the role cannot read answers 404, a readable one it may not change 403. A test fails when an operation has no row. It runs over `RebacAuthz` with the in-memory graph in `cargo test`, and against a live Pyloros with `tests/pyloros/authz_matrix.py` ([pyloros.md](pyloros.md#tests)). Only the operations listed in its `PENDING` constant (those of streams not merged yet) may answer 501: a 501 from any other operation fails, and so does a listed operation that no longer answers 501, so the list is pruned as each stream lands. The product table's expectations are written out (members and admins create shared drives, guests do not; only admins hold `drive.admin.*`), not derived from the server's role mapping.

The phase-1 use-case and API suites run over `RebacAuthz` too: with `RUSTDRIVE_TEST_AUTHZ=rebac`, `FakeWorld` wires `RebacAuthz` over `MirroredRebac`, an in-memory graph computed from those relationships for the fake database's drives, members and nodes. CI runs it as the `test-rebac-authz` job ([ci.md](ci.md)).

### Sharing

Grants, groups and shared-with-me are described in [api/sharing.md](api/sharing.md). For authorization:

- **Tuples.** A grant is one relation on its file or folder: `viewer`, `commenter`, `editor` or `owner` for a user, `viewer_group` or `editor_group` for a group, `viewer_org` for the organization. A group membership is `member` on the group, for a user (`crates/application/src/usecases/sharing/tuples.rs`). They are written through the outbox like every other tuple, and compensated the same way: a grant, role change, revocation, transfer, membership change or group deletion whose delivery fails is undone in the database (only while nothing changed it since) and answers 503.
- **Subjects stay in the tenant.** A grant or membership names only a user recorded in `tenant_users` (filled on each user's first request to the tenant), a group of the tenant, or the tenant's own organization; anything else is 422 `invalid_subject` before a tuple is written. Pyloros resolves organization membership itself.
- **Shared with me never trusts the graph for tenancy.** Candidates come from the tenant's `share_index` rows; each page is confirmed with bulk checks. `lookup_resources` is not used.
- **Ownership.** The owner of a personal drive keeps `manage` on everything in it as the drive's organizer, also after transferring a node; the transfer gives the new owner an `owner` grant and turns the caller's grant into the role they keep.

### Decision cache

Each API node keeps ReBAC decisions in a cache (`CachedRebac`, `crates/application/src/authz/cache.rs`) keyed by tenant, user, permission and object, for `authz.cache_ttl_seconds` (5 s). Only allows and denials are cached. A Pyloros error or timeout is never cached and answers 503: access is never granted or refused on a failed check. Clears are per tenant, so one tenant's sharing activity does not empty the other tenants' entries.

- **Same node.** A relationship write through the cache clears its tenant before returning, so the node that grants or revokes answers with the new graph at once.
- **Other nodes.** A transaction that commits events publishes its highest `seq` on the event bus (Postgres `NOTIFY` on `rustdrive_events`; the payload is the `seq` only). Every node's `CacheInvalidator` (`crates/application/src/authz/invalidation.rs`) reads the safe watermark and asks the event log which tenants committed one of these kinds since the watermark it last read: `permission.added`, `permission.removed`, `file.moved`, `file.restored`, `drive.member_added`, `drive.member_removed`, `group.member_added`, `group.member_removed`, `group.deleted`. It clears those tenants. Another node denies a revocation within tens of milliseconds (`crates/bin/rustdrive/tests/decision_cache.rs`); the requirement is 2 s.
- **Delivery window.** The event commits before the outbox delivers the change to Pyloros, so a check on another node in between still sees the old graph. After a clear from the bus, a node therefore stores no decision of the cleared tenants for `authz.pyloros.write_timeout_ms` plus 1 s (the outbox lease margin); answers are passed through uncached. An answer to a check sent during that period is not stored either, even when it returns later.
- **Open writers.** The watermark waits for transactions still writing events. The invalidator waits at most 200 ms; past that it clears every tenant (with the same quiet period) and reads again on the next wake-up, so a slow writer in one tenant cannot hold back a revocation in another.
- **Lost wake-ups.** Each wake-up re-reads from the last watermark, so a lost one is made up by the next. After the listener connection drops, it reconnects and every subscriber re-reads. When the event log cannot be read, every tenant is cleared.
- **Not covered by the bus.** Creations (`file.created`, `drive.created`) do not clear caches: a new object only adds access, so the worst case is a denial cached for an object whose tuples had not landed yet, until the TTL. A change the relay delivers after the delivery window is followed by a hidden `relationships.delivered` event of its tenant, which is one of the kinds above, so other nodes clear that tenant then (design D-2.4 rule 4).

### Relationship delivery (outbox)

Every change to the graph is written to the `relationship_outbox` table in the same Postgres transaction as the domain rows, then delivered (design D-2.4):

- **Request path.** After commit, the use case claims its entries and writes each batch to Pyloros within `authz.pyloros.write_timeout_ms`. On success the entries are marked delivered and the local decision cache is cleared. On failure a compensating transaction undoes the domain change and the request answers 503: a created folder, file or copy is removed (an uploaded file's upload is kept, so the client can commit again), a move is moved back, a restore goes back to the trash, a membership change is reverted. When the outcome is unknown (a timeout or a 5xx), the inverse batch is enqueued and delivered too. A rejected write changed nothing and is only cancelled.
- **Only if nothing changed since.** The compensation runs after the commit, so another request may have changed the same rows in between. It locks them and undoes the operation only while they still hold what it wrote: the same member row (role, who set it and when), the same node revision and parent, a created subtree with nothing added or moved in. Otherwise the later change stays, the request still answers 503, and the failed entry goes to the relay, which delivers it and then the later change in commit order. The graph therefore always ends where the domain is.
- **What is written.** Each node has a `parent` tuple, written on create, upload commit (new files only), copy, restore and move; a move deletes the old tuple and writes the new one in one batch. Deleting a node for good (permanent delete, emptying the trash, the trash purge) deletes the `parent` tuples of every deleted node. A drive gets its `organizer` (the owner of a personal drive, the creator of a shared one) and the `parent` tuple of its root folder. A shared-drive member gets `drive#member` plus an `editor` grant on the root folder (write access); an organizer gets `organizer` (manage access).
- **Sharing waits its turn.** An entry whose object has an older pending entry (a backlog, or the inverse of an earlier compensation the relay still owes) cannot be claimed on the request path. Most use cases then answer 2xx and leave the entry to the relay. Sharing changes (grants, role changes, revocations, transfers, group membership changes and group deletion) must be in force when they answer, so they wait instead: they claim the entry once the older ones are delivered, or see the relay deliver it, for at most the claim lease (`2 × authz.pyloros.write_timeout_ms + 5 s`). Past that they are compensated like an unknown outcome and answer 503.
- **Kept for the relay.** Two failures leave their entries pending for the relay instead of cancelling them. A created drive is not removed (the request still answers 503; the drive shows up once the relay delivers). A client that retries `POST /v1/drives` after such a 503 creates a second shared drive, so clients should list their drives before retrying. An item restored to the drive root because its folder is gone goes back to the trash, but stays at the root, so its new `parent` tuple must still be delivered.
- **Relay.** The `rebac.outbox_relay` singleton (worker role, every second) delivers pending entries the request path left behind: unleased entries older than `authz.pyloros.write_timeout_ms` and entries whose lease expired, in commit order per object. An entry whose write failed with an unknown outcome is retried after an exponential backoff (1 s, doubling, at most 5 minutes); the later entries that change one of its objects wait for it, and an unreachable Pyloros ends the pass. The relay runs only when Pyloros is the backend. After each round it appends a hidden `relationships.delivered` event per tenant and wakes the event bus, so other nodes drop the decisions they cached before the late delivery.
- **Failed entries.** A batch Pyloros rejects (an invalid assignment, a model that does not match) is never sent again: it is marked `failed`, and so is a pending row that no longer decodes. A failed entry leaves the pending set, so it no longer holds back later changes to its objects: one bad batch cannot block a revocation behind it. The graph then misses that one change, so the relay's tick fails with a warning in the worker log (`singleton tick failed`, `singleton = rebac.outbox_relay`) naming how many entries failed. List them with `SELECT id, tenant_id, payload, last_error FROM relationship_outbox WHERE state = 'failed'`. Once the cause is fixed (usually the installed model), put an entry back with `UPDATE relationship_outbox SET state = 'pending', retry_at = NULL WHERE id = ...`; it keeps its place in commit order. Re-queue an entry only if no later delivered entry changed the same objects, or it will undo that later change; otherwise fix the tuples by hand from the domain state.
- **Backfill.** The `rebac.backfill` singleton (worker role, every 5 minutes) enqueues the tuples of data written before phase 2: drives (organizers, members) first, then every node's `parent` tuple. It pages through each tenant in id order, records its position in `rebac_backfill_progress` in the same transaction as the page's outbox entries, and so resumes where it stopped after a crash and never enqueues a page twice. Once a tenant's steps are done it is skipped. It also runs with `authz.backend = "postgres"`: the entries then wait in the outbox, and a later switch to Pyloros delivers them in order.
- **Switching to Pyloros.** Use cases enqueue their tuples with either backend, so a deployment that ran with `authz.backend = "postgres"` has a pending backlog: one entry per created node, move and membership change since phase 2, plus one entry per 100 phase-1 nodes from the backfill. The relay delivers it in commit order, one Pyloros write per entry and 100 entries per round with no pause between full rounds, so the drain takes about the backlog size times one write's latency. The commit-order check of every new write runs on an index of the pending entries' objects, so the backlog does not slow requests down. While an object still has a backlog entry, a new change to it cannot be delivered on the request path: the request answers 2xx and the relay delivers the change after the backlog, so it may take minutes to reach Pyloros. A sharing change to such an object waits for the backlog for the claim lease and then answers 503. Switch the backend outside busy hours, and watch `SELECT count(*) FROM relationship_outbox WHERE state = 'pending'` fall to near zero.
- **Pruning.** The `rebac.outbox_prune` singleton (worker role, every hour) deletes delivered and cancelled entries older than 7 days. Pending and failed entries stay.
