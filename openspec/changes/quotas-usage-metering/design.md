# Design

## Context

What exists today, read from the code at `main` (e83c1b98) and from Pyloros at the pinned commit `7b0b5ff` (tag v0.1.0, `deploy/pyloros/build-image.sh`):

- **No quota.** `tenants.quota_bytes` (`migrations/0002_tenants.sql`) is never set by a use case (`crates/application/src/usecases/tenancy.rs` inserts `None`) and nothing enforces it. The operator API only shows it (`crates/adapters/postgres/src/shard_admin.rs` `usage_among`, `crates/api-types/src/operator.rs`, `crates/tui/src/screens/operator/{usage,tenants,tenant,overview}.rs`).
- **Usage is physical.** `report usage` / `/v1/operator/usage` (`crates/bin/rustdrive/src/admin/reports.rs`, `shard_admin.rs`) sums `blobs.size` of active blobs. `blobs.size` is plaintext size (`crates/domain/src/blob.rs`), but blobs are deduplicated per tenant (convergent locator, `migrations/0004_blobs.sql`), shared by copies, restores and safe saves, and stay until blob GC (`migrations/1000_blob_gc.sql`). That is the operator's cost, not the tenant's stored data.
- **Logical size is in `versions.size`** (`migrations/0006_versions.sql`). A trashed node keeps its versions until it is deleted for good (`migrations/0005_nodes.sql`, `0200`, `1290_nodes_purging.sql`), so `sum(versions.size)` per tenant is exactly "every stored version, trash included, at logical size".
- **Every version insert** is one of five sites, each next to `blobs().add_refs(+1)`: `usecases/upload/commit.rs` `record_version` (simple, resumable, protocol stream and S3 `CopyObject` reuse all commit through it: `simple.rs`, `finish.rs`, `reuse.rs`, `stream.rs`), `usecases/tree/copy.rs` (current version of each copied file), `usecases/versions/restore.rs` (a new version over the old blob), `usecases/tree/safe_save.rs` (the merge), `usecases/file_requests/upload.rs` (anonymous uploads, `created_by` = the request's creator).
- **Every version removal** goes through `blobs().add_refs(-1)` in three funnels: `usecases/versions/delete.rs`, `usecases/tree/mod.rs` `delete_subtree_rows` (used by the outbox undo, the virus-scan deletion, file-request cleanup) and `usecases/tree/parts.rs` `remove_part` (permanent delete, empty trash, the `trash.purge` singleton, the safe-save merge). The phase-8 departed purge deletes rows in the adapter, with the tenant's other rows.
- **Upload sessions** are durable rows with a declared `length` (`migrations/0007_uploads.sql`); protocol bodies above `simple_upload_max_bytes` run an internal resumable session with the `Content-Length` (`usecases/upload/stream.rs`), and WebDAV refuses an unknown-length body above it with 413 (`crates/interfaces/webdav/src/fs/write.rs`). S3 multipart parts are staged rows with a plaintext `size` and completion streams them through an internal resumable session (`migrations/0704_s3_multipart.sql`, `usecases/s3_multipart/complete.rs`). So every byte-adding path knows its length before it commits, and every long-lived session has a row.
- **Precedents.** Blob reference counts are exact and maintained by the use cases next to each version change (D3). The Arweave credits ledger (`migrations/0901_arweave_credits.sql`, `docs/storage/arweave.md`) is a per-tenant row a reservation locks and decrements, refusing with 402. Events are written in the transaction of the change (D9, `crates/domain/src/event.rs`); webhooks deliver only `Readers` kinds (`crates/domain/src/webhook.rs` `deliverable`) after re-checking the owner can read the node (`usecases/webhooks/deliver.rs`). The phase-8 table manifest (`crates/adapters/postgres/src/moves/manifest.rs`) gives every shard table a move rule and `tests/move_manifest.rs` fails a migration that adds a table without one; phase 9 replicates exactly those tables. WebDAV already answers 507 for `PayloadTooLarge` on PROPPATCH (`crates/interfaces/webdav/src/props.rs`). CLI exit codes are one table (`crates/cli/src/exit.rs`). Product permissions are catalogued in `deploy/pyloros/setup.py` and `crates/domain/src/access.rs`.
- **Pyloros entitlements** (the Pyloros repository at commit 7b0b5ff; paths below are relative to it):
  - Table `entitlements` (`migrations/000_baseline.sql` l.172): `user_id` XOR `organization_id`, `product_key`, `plan`, `status` (`active|revoked|expired`), `source` (`admin|stripe|nft|apple|google`), `expires_at`, `revoked_at`, `extra_metadata`. Grants are unique per owner, product and plan (`src/profile/entitlement_reports/grant.rs` `save`), so an organization can hold several active plans of one product at once.
  - `GET /api/v1/admin/entitlements` (`src/profile/entitlement_reports.rs`) filters by `user_id`, `organization_id`, `product_key`, pages with `page`/`page_size` (max 200, newest `created_at` first), returns `id, product_key, plan, token, source, status, external_ref, user_id, organization_id, created_at, updated_at, expires_at, revoked_at` and **not** `extra_metadata`. It is reached only through `administrator::operator` (`src/profile/administrator.rs`): a first-party access token (`client_bound` false, i.e. no `client_id` claim, `src/profile.rs` `user_identity`) of a user who is a Pyloros administrator. A client-credentials token of Rustdrive's service client carries `client_id` and is refused with 401. `tests/api_admin_entitlements_analytics.rs` asserts members are refused.
  - `GET /api/v1/users/me/entitlements` and the access-token claim `entitlements` (`src/effective_entitlements.sql`, `src/access_subject.sql`, `src/access_tokens.rs`) are the caller's *personal* grants merged with the grants of the caller's *primary* organization, as `product:plan` strings, with no way to tell them apart and nothing about a secondary organization selected with `X-Rustdrive-Tenant`.
  - Entitlement grant and revoke events (`entitlement_granted`, `entitlement_revoked`, `src/profile/wasm_hooks/delivery.rs`) go only to Pyloros' own WebAssembly hooks, which have no imports and no network (`docs/writing-a-hook.md`: "`allow_network` is stored and reported. A component has no network access whatever its value"). Pyloros' outbound signed webhooks (`docs/webhooks.md`, `src/profile/registration.rs` `enqueue_event`) are produced only for `user.registered`, `user.deleted`, `role.granted`, `role.revoked` and `webhook.test`. Nothing pushes an entitlement change out of Pyloros.
  - Store purchases (Stripe, Apple, Google; `src/profile/billing_grants.rs`) grant entitlements to the buying **user** only. Organization entitlements come only from administrator grants (`POST /api/v1/admin/entitlements` with `organization_id`, `docs/hooks.md` "Deliver entitlement hooks").
  - There is no usage, metering or analytics ingestion endpoint (the only billing routes are `/api/v1/billing/{stripe/checkout,apple/validate,google/validate}` and `/api/v1/webhooks/stripe`; `/api/v1/admin/analytics/*` are read-only sign-in analytics).
  - A grant needs a registered, active product (`grant.rs`: "Unknown or inactive product"); `deploy/pyloros/setup.py` registers no `rustdrive` product today.

Architecture references: [docs/architecture.md](../../../docs/architecture.md) decisions D1 (hexagonal ports), D3 (refcounted per-tenant blobs: logical vs physical), D5 (Pyloros), D6 (Postgres singletons and jobs), D9 (one event per change, in its transaction), D10 (Termite in TUI and CLI), D11 (web MVVM); the phase-8 tenant-per-shard decision (usage lives on the tenant's shard) and phase 9's online move.

## Goals / Non-Goals

**Goals:**
- A tenant's stored logical bytes plus its reservations never exceed its limit because of a concurrent race; a user's never exceed their cap.
- No request path calls Pyloros; a Pyloros outage never blocks a read and never shrinks a limit.
- Counters are exact in normal operation and self-correcting when a bug or a manual SQL fix makes them drift.
- One place in the application decides; every interface maps the same `quota_exceeded` to its protocol.

**Non-Goals:** see the proposal. In particular no push to Pyloros, no limits other than storage bytes, no Pyloros webhook receiver.

## Decisions

### Q1. Plan table in configuration; limits resolved into the tenant's shard
`quotas.plans.<plan>.storage_bytes` (u64, required per plan; `<plan>` matches Pyloros' `plan` string, `^[a-z0-9][a-z0-9_.-]{0,63}$`) is the table; future limits become sibling keys (`max_files`, …) of the same plan entry. `quotas.fallback_plan` (default `free`) must name a configured plan when any plan is configured; startup refuses otherwise. With no plans configured, enforcement is off installation-wide (counters, levels and snapshots still run; levels are not computed without a limit). The plan sync (Q5) writes the resolved `plan_limit_bytes` next to the cached plan in `tenant_quotas`, and re-resolves it from the configuration on every pass even when Pyloros does not answer, so a configuration change applies within one sync interval without a migration. The commit path reads the limit from the shard (one row it already locks), never from configuration directly, so all nodes enforce the same number even during a rolling configuration change.

Effective tenant limit = `override_bytes` if set, else `plan_limit_bytes`; `NULL` (no plans configured) means unlimited.

### Q2. Which entitlement names the plan
Only **organization** entitlements of product key `quotas.product_key` (default `rustdrive`) count (owner decision 2). A grant is *current* when `status = 'active'`, `revoked_at IS NULL` and `expires_at` is null or after the sync time, the same rule as Pyloros' `effective_entitlements.sql`. Among current grants, the one whose plan resolves to the largest `storage_bytes` wins (ties by plan name), so a tenant briefly holding an old and a new plan during an upgrade gets the better one. A current grant with an empty plan or a plan missing from the table is ignored when another current grant resolves; when none resolves the tenant gets `quotas.fallback_plan`, the sync records `plan_status = 'unknown_plan'` with the offending names, and `rustdrive_quota_unknown_plan_tenants` alerts the operator (who adds the plan to the table or sets an override). No current grant (never granted, revoked, expired) → `quotas.fallback_plan`, `plan_status = 'fallback'`. Expiry is only applied by a successful sync (Q6), so a renewal Rustdrive could not see during an outage never downgrades a tenant.

### Q3. How Rustdrive reads entitlements: the entitlement directory, through a port
Port `EntitlementDirectory::organization_entitlements(org, product_key) -> Result<Vec<Entitlement>, Unavailable>` (application), adapter `PylorosEntitlementDirectory` in `crates/adapters/auth-pyloros`, which calls `GET /api/v1/admin/entitlements?organization_id=<org>&product_key=<key>&page_size=200` and follows `page` until `total` is reached. One organization per call: filtering by organization bounds the answer to that tenant's few grants, and offset paging over all `rustdrive` grants would skip rows inserted while it pages (newest first). The adapter takes its bearer from a `TokenSource` so the credential is configuration, not code.

Rejected sources: the access-token `entitlements` claim and `GET /api/v1/users/me/entitlements` mix the user's personal grants with the primary organization's and say nothing about an organization selected with `X-Rustdrive-Tenant`, so one member's personal grant would change the whole tenant's plan; they also exist only while a user is signed in.

**Conflict with the pinned Pyloros (see "Conflicts" below):** the directory refuses Rustdrive's client-credentials service client (401, `client_bound`). Q4 settles what ships.

### Q4. Plan source modes, because Pyloros v0.1.0 cannot be read by a service and pushes nothing
`quotas.plan_source`:
- `pyloros` — the sync reads the directory with the service client (`authz.pyloros.client_id`, client credentials, scope `entitlements:read`). This needs a Pyloros change: the admin entitlement directory accepting a service-client token with a read scope (filtered by organization), filed as a ROADMAP follow-up next to the `MAX_DEPTH` request. Against v0.1.0 every call answers 401, which the sync treats as unavailable (Q6) and reports as `plan_status = 'unauthorized'`; startup logs a warning when the Pyloros discovery or a probe call shows the gap.
- `operator` (default while the pin is v0.1.0) — no Pyloros call: the operator records the plan Pyloros sold with `rustdrive admin quota plan --tenant <org> --plan <name> [--expires <time>]` (audited `quota.plan_changed`, actor `operator:cli`, like `admin credits grant`). Resolution, fallback on expiry and everything downstream are identical, so switching to `pyloros` later is a configuration change.

No webhook receiver ships: Pyloros emits no entitlement webhook (its entitlement events reach only network-less WebAssembly hooks), so the "webhook-driven sync" the request assumed is impossible at the pin. Until it is, freshness comes from the sync interval plus an explicit refresh (`POST /v1/admin/usage/refresh-plan`, `rustdrive admin quota sync`), which enqueues a `quotas.plan_sync_tenant` job for that tenant only. A receiver for future `entitlement.*` webhooks would call the same per-tenant sync and is backlog.

Considered and rejected for `pyloros` mode at v0.1.0: signing Rustdrive in as a dedicated Pyloros administrator account (first-party password login and refresh token). It works against the pin, but it gives an unattended server every Pyloros admin power (grant entitlements, delete users, edit hooks) to read one table; the `TokenSource` seam would allow it without redesign if the owner accepts that risk (open question 1).

### Q5. Plan sync singleton per shard
`quotas.plan_sync` (D6 singleton, one per shard like `trash.purge`) walks the shard's resident tenants (`active` residency; `fenced`/`importing`/departed are skipped) every `quotas.sync_interval_seconds` (default 900), spread over the interval, at most `quotas.sync_concurrency` (default 4) Pyloros calls at a time and `quotas.sync_timeout_ms` (default 5000) each. For each tenant it resolves the plan (Q2), and in one transaction updates `tenant_quotas` (`plan`, `plan_status`, `entitlement_id`, `entitlement_expires_at`, `plan_limit_bytes`, `synced_at`, `sync_error = NULL`, `sync_failures = 0`), writes `quota.plan_changed` (hidden, audited) when the plan or limit changed, and recomputes the tenant's level (Q13), writing a level event if it moved. A new tenant gets its `tenant_quotas` and `tenant_usage` rows in the tenant-creation transaction with the fallback plan and `synced_at = NULL`, and its first sync is enqueued as a job, so a new organization's real plan applies within seconds, not one interval. Ports: `EntitlementDirectory`, `QuotaRepo` (in `Tx`), `Clock`, `QuotaPolicy` (configuration).

### Q6. Pyloros unavailable: fail open on the cached plan
A timeout, connection error, 401/403 (`unauthorized`), 429 or 5xx leaves `plan`, `plan_limit_bytes` and the entitlement fields untouched and only records `sync_error`, increments `sync_failures` and the `rustdrive_quota_plan_sync_failures_total{reason}` counter. The limit therefore never shrinks because Pyloros is down; it can grow only through an override. `rustdrive_quota_plan_sync_age_seconds` (max over the shard's tenants) alerts after `quotas.sync_stale_alert_seconds` (default 3600). Enforcement reads only the shard, so reads, deletes and uploads within the cached limit keep working through any Pyloros outage. A tenant that has never synced has the fallback plan; with `quotas.fallback_plan` sized generously an outage at onboarding blocks no one in practice, and an operator override covers the rest.

### Q7. Operator override, set by operator commands only
`rustdrive admin quota override --tenant <org> (--bytes <n> | --clear) --reason <text>` writes `tenant_quotas.override_bytes`, `override_reason`, `override_by`, `override_at` and `quota.override_set` (hidden, audited) in one transaction and recomputes the level. It is an operator command, not REST: the operator API stays read-only (`operator-api` "Operator API is read-only"), and a tenant admin must not raise their own limit. The override replaces the plan limit (it may be lower or higher). `tenants.quota_bytes` is expanded into it: migration 1302 copies any non-null value into `override_bytes` with reason `migrated from tenants.quota_bytes`; from this release nothing reads the column; a later contract release drops it ([docs/ops/upgrades.md](../../../docs/ops/upgrades.md) gets the row).

### Q8. What counts and who is "the user"
Tenant usage = `sum(versions.size)` of the tenant's versions (every version of every file, live or trashed, until deleted for good) — logical size, never reduced by deduplication or shared blobs. Pending = `sum(uploads.length)` of upload sessions in `active` or `committing` (the reservations, Q10). A user's usage = the same sums restricted to `versions.created_by = subject` and `uploads.created_by = subject`.

The per-user rule is **the uploader** (the version's `created_by`), because:
- the cap exists to limit what one person adds; charging the drive owner instead would let a capped user write without limit into any shared drive, and charging a node "owner" is impossible without a ReBAC walk (owners are grants in Pyloros, and ownership transfer keeps a node in its drive, `sharing` "Transfer ownership");
- attribution never changes, so moves (also across drives), renames, shares, ownership transfers, trash and trash restores touch no counter;
- copy, version restore and the safe-save merge already write the caller as `created_by`, and file-request versions already carry the request's creator (`file_requests/upload.rs` `new_file`), which is exactly owner decision 3's "anonymous uploads count against the owner";
- the reconcile can recompute it from one indexed column.

Consequences documented in `docs/quotas.md`: a user's file in someone else's personal drive counts against the user who uploaded it, and deleting it (by whoever may) frees that user's usage; a departed user's versions stay attributed to them until deleted, visible to the admin in the per-user list.

Not counted: metadata documents, labels, annotations, comments, hook outputs, IPFS pins (copies outside RustFS with their own pinning accounting), Arweave archives (charged to the phase-6 credits ledger), published sites (they serve existing versions), events and audit rows, staged S3 multipart parts before completion (temporary, swept by `s3.multipart_expiry`; they are fast-checked, Q11). A crypto-shredded version still counts until its row is deleted (open question 3).

### Q9. Transactional counters next to the refcounts
Tables (shard, tenant-scoped, `Copy` rule in the move manifest):
- `tenant_usage(tenant_id PK, logical_bytes, reserved_bytes, peak_bytes, level smallint, reconciled_at, updated_at)` — the hot row.
- `user_usage(tenant_id, subject_id, logical_bytes, reserved_bytes, cap_bytes NULL, cap_set_by, cap_set_at, level, updated_at, PK (tenant_id, subject_id))` — counter and cap in one row so a charge is one conditional statement per scope.
- `tenant_quotas(tenant_id PK, plan, plan_status, entitlement_id, entitlement_expires_at, plan_limit_bytes, synced_at, sync_error, sync_failures, override_bytes, override_reason, override_by, override_at)` — written by the sync and by operators, read by every charge.
- `usage_snapshots(tenant_id, day date, logical_bytes, peak_bytes, reserved_bytes, physical_bytes, versions, plan, limit_bytes, taken_at, PK (tenant_id, day))`.

All byte columns are `bigint CHECK (>= 0)`. Index `versions (tenant_id, created_by)` for the per-user reconcile (built `CONCURRENTLY` in its own migration).

The application owns the accounting, beside the blob reference counts (D3): a new `quota` module with `charge(tx, scope, bytes, Reservation)`, `release(tx, tenant, &[(SubjectId, bytes)])`, `reserve`/`unreserve`. The five version-insert sites call `charge` in the same transaction as `versions().insert` and `add_refs(+1)`; the three release funnels call `release` with the sizes and creators of the versions they deleted (`TreeRepo::delete_subtree`/`delete_nodes` return them in `DeletedNode`, as they already return the blob IDs; `versions().delete` already has the row). The helpers `content::reference_version` and `content::release_versions` wrap the refcount and the counter together so no site can do one without the other. A database trigger was considered: it would catch cascades by construction, but the charge must be a conditional check whose refusal and level event the use case owns, so a trigger would split one rule between SQL and Rust; the reconcile (Q12) and the counter-invariant test (task 2.9) cover forgotten paths instead. The departed purge and the online move need no accounting: the counter rows are tenant rows that are purged or replicated with the versions they count.

Lock order is always `tenant_usage` then `user_usage` rows in subject order, so charges and releases cannot deadlock; the hot tenant row is held only for the rest of a short commit transaction (no transaction spans blob work since 2026-12-11). Contention on one tenant row is the accepted cost; striping the row is the documented escape (risk table).

### Q10. Reservations: durable sessions reserve their declared length; short requests check at commit
- **Resumable (tus) creation** with `Upload-Length` (and the internal sessions of protocol bodies over `simple_upload_max_bytes`, S3 completion included) reserves `length` in the transaction that inserts the `uploads` row: `UPDATE tenant_usage SET reserved_bytes = reserved_bytes + $n WHERE tenant_id = $t AND (limit IS NULL OR logical_bytes + reserved_bytes + $n <= limit)` joined with `tenant_quotas`, then the same on the caller's `user_usage` row (upserted) against `cap_bytes`. Zero rows updated is `quota_exceeded` and nothing is inserted. The reservation is the session row itself: no reservations table, its expiry is the upload's (`UploadExpiry` releases it in the transaction that drops the row), `terminate_upload` releases it, and the reconcile recomputes `reserved_bytes` from the sessions.
- **The session's commit** settles: `logical += size, reserved -= length` (equal for a complete upload). It is never refused, even if the limit was lowered meanwhile: what was reserved may be stored.
- **Short requests** (simple uploads up to 32 MiB, WebDAV bodies of unknown length within that bound, copy, version restore, `CopyObject` reuse, file-request uploads) take no reservation: their commit runs the same conditional statement on `logical_bytes` (`logical + reserved + size <= limit`) and fails the transaction with `quota_exceeded`. A request with a known length is also fast-checked before any byte is read (Q11).

Two uploads racing for the last free bytes therefore serialize on the tenant row: the second conditional update sees the first one's bytes and is refused. Stored plus reserved bytes never exceed the limit through a race (no overshoot). The only way above the limit is a lowered limit (downgrade, override, cap), which refuses new bytes until deletions bring usage back.

Alternative rejected: a separate reservation ledger with leases for every request. Short requests gain nothing from reserving (their commit is the check), and long sessions already have a durable row with an expiry.

### Q11. Fast checks before bytes move
A non-locking read of `tenant_usage`/`user_usage`/`tenant_quotas` (`quota::precheck(scope, bytes)`) refuses early, before the body is read: REST simple upload by `Content-Length`, WebDAV `PUT` by `Content-Length` or `X-Expected-Entity-Length`, S3 `PutObject` by `Content-Length`/`x-amz-decoded-content-length`, every S3 `UploadPart`/`UploadPartCopy` by its length (the part plus the upload's already staged parts), copy by the subtree's current-version total. It is advisory (it can pass and the commit still refuse); it only spares a client uploading bytes that cannot be stored. Clients sending `Expect: 100-continue` get the refusal before sending the body.

### Q12. Reconcile on a consistent snapshot, applied as a delta
`usage.reconcile` (per-shard singleton) visits each resident tenant every `usage.reconcile_interval_seconds` (default 21600), spread. In one `REPEATABLE READ, READ ONLY` transaction it reads the tenant's counter rows **and** recomputes the sums (Q8) from `versions` and `uploads`: because every counter change commits atomically with the rows it counts, the snapshot's `computed − counter` is exactly the drift at that instant. A second short transaction applies `logical_bytes = logical_bytes + drift` (and `reserved_bytes`), which keeps every change committed after the snapshot. No lock is held while summing, so uploads never wait on the reconcile; the price is one snapshot per tenant held for the duration of its sums (bounded by `usage.reconcile_timeout_seconds`, default 300, and logged with the tenant's version count). A non-zero drift writes `usage.corrected` (hidden, not always audited, with old and new values per scope), recomputes levels and feeds `rustdrive_usage_drift_bytes{scope}` (histogram of absolute drift) and `rustdrive_usage_corrections_total{scope}`; an alert fires when corrections recur. User rows whose sums are zero, with no cap and no reservation, are deleted. A tenant whose `reconciled_at` is null (just migrated) is not enforced (fail open) and gets no level events until its first reconcile, which the worker runs for such tenants first at start. `rustdrive admin usage reconcile --tenant <org> [--dry-run]` runs one tenant now and prints the drift.

### Q13. Levels, hysteresis and events
Levels per scope: `0` (< 80 %), `80`, `95`, `100` (≥ 100 %), computed from **committed** `logical_bytes` against the effective limit (reservations would make levels flap). Thresholds `quotas.warning_levels` default `[80, 95]`. A level rises as soon as a threshold is crossed and falls only when usage drops `quotas.hysteresis_percent` (default 2) points below it, so usage hovering at 80 % does not alternate events. Each rise writes `quota.warning` (`level` 80 or 95) or `quota.exceeded` (`level` 100); a fall to `0` writes `quota.cleared`; falls between warning levels update the stored level silently. Every level event carries `scope` (`tenant` or `user`), `subject` (user scope), `level`, `previousLevel`, `usedBytes`, `limitBytes`, `plan` (tenant scope). They are written in the transaction of whatever moved the level: a commit, a release, the sync, an override, a cap change or a reconcile correction. A commit or release thus writes at most two extra event rows besides its own (D9's "one event per change" already admits several events per transaction, as the safe-save merge does).

### Q14. Event audience: a new feed visibility
`FeedVisibility::Quota` for `quota.warning`, `quota.exceeded`, `quota.cleared`: visible to principals of the tenant holding `drive.admin.quotas`, and, for a user-scope event, to the user it names. The change feed and the SSE stream show them only to such principals and only when the request is not narrowed to a drive or folder (they belong to no node). Webhooks deliver them (`deliverable` gains this visibility) to subscriptions whose filter names no drive, folder or MIME type and whose kinds include them (or are empty); the re-check at each attempt resolves the subscription owner's permissions through the existing `RoleDirectory` (phase 5 C11) instead of `readable_nodes`, and skips with `skipped_unauthorized` when the owner lost the permission and is not the named user. `quota.plan_changed`, `quota.override_set`, `quota.cap_set` and `usage.corrected` are `Hidden` and audited (`usage.corrected` is not always audited: it records counters, not decisions).

### Q15. Permission and API surface
New product permission `drive.admin.quotas` ("Set user storage caps and read tenant usage"), held by `rustdrive:admin` by default (`deploy/pyloros/setup.py` `PRODUCT_PERMISSIONS`, `crates/domain/src/access.rs`). Admin endpoints need it and the `rustdrive:admin` scope, like the other `/v1/admin/*` areas.

| Endpoint | Needs | Answer |
| --- | --- | --- |
| `GET /v1/usage` | `rustdrive:read` | `{tenant: {usedBytes, pendingBytes, limitBytes, level, plan}, caller: {usedBytes, pendingBytes, capBytes, level}, enforced}`; `limitBytes`/`capBytes` null when unlimited. Every member and guest may read it: explaining a refusal needs the tenant's figure. No physical size, no other user's figure |
| `GET /v1/admin/usage` | permission + admin scope | the above plus `planStatus`, `entitlementExpiresAt`, `syncedAt`, `syncError`, `overrideBytes`, `overrideReason`, `reconciledAt` |
| `GET /v1/admin/usage/users?sort=used\|cap&pageSize&pageToken` | permission + admin scope | per user: `subject`, `usedBytes`, `pendingBytes`, `capBytes`, `level` |
| `PUT /v1/admin/usage/users/{subject}/cap` `{capBytes}` / `DELETE` | permission + admin scope, `rustdrive:write` | `200`/`204`; subject not in `tenant_users` → 422 `invalid_subject`; writes `quota.cap_set` and recomputes the user's level |
| `POST /v1/admin/usage/refresh-plan` | permission + admin scope | `202`; enqueues the tenant's sync job (deduplicated, at most one per minute) |
| `GET /v1/admin/usage/snapshots?from&to` | permission + admin scope | daily rows without `physicalBytes` |
| `GET /v1/operator/usage/snapshots?org&from&to&pageSize&pageToken` | install `drive.operator.read` + admin scope | daily rows with `physicalBytes`, fan-out per shard (partial results rule) |

Operator API additions: tenants, tenant and usage answers gain `logicalBytes`, `limitBytes` (effective), `plan`, `planStatus`, `level`; `quota_bytes` becomes the effective limit, and the existing `bytes`/`blobs` stay the physical figures, so the operator sees the deduplication saving.

### Q16. The quota error on every interface
`ErrorCode::QuotaExceeded` (`quota_exceeded`), raised only by `quota::charge`/`reserve`/`precheck`, with `scope`, `limitBytes`, `usedBytes`, `requiredBytes`:
- REST and WebDAV: `507 Insufficient Storage`, problem+json with those members (WebDAV: `text/plain` reason, as `hook_rejected` does). tus creation answers 507 on `POST /v1/uploads`.
- S3: `403 QuotaExceeded` (`<Code>QuotaExceeded</Code>`, message naming the scope). Rationale: S3 has no standard quota code; Ceph RGW, the most deployed S3-compatible server with quotas, answers `QuotaExceeded` with 403, and so do RGW-based services (Linode/Akamai Object Storage), so S3 tools already print it meaningfully. A 4xx is essential: AWS SDKs and most S3 clients retry 5xx (a 507 would make them re-send multi-gigabyte bodies with backoff), while they surface 4xx at once. `EntityTooLarge` (400) was rejected: it means one object exceeds the protocol's size limit, which misleads users and some clients split and retry. MinIO's `XMinioAdminBucketQuotaExceeded` is vendor-prefixed and tied to bucket quotas.
- MCP: a tool error (`isError: true`) whose text names the scope and the free bytes, code `quota_exceeded` in structured content.
- CLI: exit code 7 "Storage quota exceeded" for any 507; the message names the scope and the figures.
- TUI: the transfer fails with "quota exceeded (tenant|your cap)", no retry offered until usage changes.
- Public file-request upload (`/v1/r/...`): 507 with a generic `quota_exceeded` detail and no figures (the uploader is anonymous).

Reads, deletes, moves, renames, shares, links, trash and trash restore, metadata and the safe-save merge (its net change is never positive: it removes the saved file's versions, which include the one it adds) never call `charge`.

### Q17. Snapshots for metering
The reconcile singleton, on its first visit of a tenant after 00:00 UTC, writes yesterday's `usage_snapshots` row from the counters (logical, reserved, `peak_bytes`, version count, plan, effective limit) plus `physical_bytes` (`sum(blobs.size)` of active blobs, the operator view), then resets `peak_bytes` to the current logical bytes in the same transaction (`peak_bytes` is maintained by every charge as `greatest(peak_bytes, logical_bytes)`). A missed day (worker down) is written late with `taken_at` showing when; days are never back-filled with guesses. Snapshots are kept `usage.snapshot_retention_days` (default 400) and pruned by the same singleton. Snapshots write no event (derived data, like checkpoint anchors). Export: the two snapshot endpoints and `rustdrive admin usage snapshots --tenant <org>|--all --from --to [--csv]`. Pyloros has no ingestion endpoint, so nothing is pushed.

### Q18. Sharding and moves
All four tables are tenant rows on the tenant's shard with the `Copy` move rule and `Rows` purge (`manifest.rs`, checked by `tests/move_manifest.rs`), so phase 8's fenced move copies and checksums them and phase 9's publication replicates them; the counters stay consistent with `versions` and `uploads` because replication applies whole transactions. The sync and reconcile skip tenants that are not `active` on their shard, so a destination never syncs or reconciles an importing tenant and a fenced source does not write. After cut-over the destination's singletons pick the tenant up on their next pass. No catalog table is needed.

### Q19. Surfaces
- Web (D11): `UsageVM` (polls `GET /v1/usage` every 60 s and after each upload; listens to quota events on the SSE stream for admins) drives a usage bar in the app shell sidebar (caller's figure against `capBytes` when set, tenant figure against `limitBytes`, colors at 80/95/100) and a warning banner at ≥ 80 % (dismissible per session, not at 100 %). The upload queue shows `quota_exceeded` with the scope. `UsageAdminVM` drives `/admin/usage`: plan, status, sync time, override (read-only), refresh, per-user table with cap editing, 30-day snapshot chart. Behind the admin route rule of phase 5 (re-sign-in with `rustdrive:admin`).
- TUI (D10): Files status line shows the caller's usage; Home gains a usage tile; Admin → Usage lists users and sets or clears caps (typed confirmation not needed: reversible). Transfer failures show the quota reason.
- CLI: `rustdrive usage [--json]` (Termite panel); exit code 7.
- WebDAV: `DAV:quota-available-bytes` and `DAV:quota-used-bytes` (RFC 4331) on collections in PROPFIND, from the caller's tighter scope, so Finder and Windows show free space.
- Operator commands (server binary, no REST): `rustdrive admin quota plan|override|status|sync`, `rustdrive admin usage reconcile|snapshots`.

### Q20. Configuration
`quotas.plan_source` (`operator`|`pyloros`, default `operator`), `quotas.product_key` (`rustdrive`), `quotas.plans.<plan>.storage_bytes`, `quotas.fallback_plan` (`free`), `quotas.warning_levels` (`[80, 95]`), `quotas.hysteresis_percent` (2), `quotas.sync_interval_seconds` (900), `quotas.sync_concurrency` (4), `quotas.sync_timeout_ms` (5000), `quotas.sync_stale_alert_seconds` (3600), `usage.reconcile_interval_seconds` (21600), `usage.reconcile_timeout_seconds` (300), `usage.snapshot_retention_days` (400). Two new singletons raise the documented `database.lock_connections` minimum by two.

### Ports and adapters

| Port (application) | Adapter | Used by |
| --- | --- | --- |
| `UsageRepo` (in `Tx`): charge/release/reserve/unreserve conditional updates, levels, per-user page | `adapters/postgres` `usage.rs` | `quota` module, usage use cases |
| `QuotaRepo` (in `Tx`): `tenant_quotas` read/write, caps | `adapters/postgres` `quotas.rs` | plan sync, override, caps, charge |
| `UsageSnapshotRepo` and `UsageReconcileReader` (consistent-snapshot sums) | `adapters/postgres` `usage_reconcile.rs` | `usage.reconcile` |
| `EntitlementDirectory` with `TokenSource` | `adapters/auth-pyloros` `entitlements.rs`; `OperatorPlans` (reads `tenant_quotas` as set by the CLI) for `operator` mode; a fake | `quotas.plan_sync` |
| `RoleDirectory` (existing) | `adapters/auth-pyloros` | webhook re-check of quota events |
| `EventRepo`, `JobQueue`, `SingletonLock`, `Clock` (existing) | existing | all of the above |

## Conflicts with the owner's inputs and what the code or Pyloros supports

1. **Webhook-driven sync is impossible at the pin.** Pyloros emits no outbound webhook for entitlement changes; its `entitlement_granted`/`entitlement_revoked` events reach only its own WebAssembly hooks, which cannot make network calls. Design: polling plus an explicit refresh; a receiver is backlog.
2. **The existing service client cannot read the entitlement directory.** `GET /api/v1/admin/entitlements` accepts only a Pyloros administrator's first-party token; client-credentials tokens get 401. Design: `pyloros` mode needs a Pyloros change (follow-up); `operator` mode is the default until then (Q4). The only v0.1.0-compatible automatic path is a dedicated admin account, rejected for its privileges (open question 1).
3. **Self-service billing grants user entitlements, not organization ones.** Stripe, Apple and Google purchases write `user_id` grants; only an administrator grant names an organization. With owner decision 2 (organization entitlement), a user buying "Rustdrive Pro" in Pyloros does not change their tenant's plan. Open question 2.
4. **`extra_metadata` is not exposed** by the directory, so per-tenant limits cannot ride on the entitlement; the plan name is the only signal, which matches decision 2's config table.
5. **`tenants.quota_bytes` already exists** but was never enforced; it is folded into the operator override (Q7) rather than given a second meaning.
6. **"Admin override per tenant"** is read as operator-only (CLI), because the operator API is read-only by its spec and a tenant admin raising their own limit would bypass the plan; tenant admins set per-user caps only.

## Risks / Trade-offs

No risk-register item is tied to this backlog change; it adds these.

| Risk | Mitigation |
| --- | --- |
| A path that adds or removes versions forgets the counter | Accounting wrapped with the refcount in `content::reference_version`/`release_versions`; a Postgres test sweeps every use-case scenario and asserts counters equal recomputed sums (task 2.9); the reconcile corrects and alerts on recurring drift |
| Hot tenant row serializes commits of a busy tenant | Commit transactions are short (no blob work inside); load test with 200 concurrent uploads to one tenant in the phase-7 harness (task 3.9); documented escape: stripe `tenant_usage` into N rows summed on check |
| Pyloros unreachable or unreadable (v0.1.0) | Fail open on the cached plan; never shrink on error; staleness metric and alert; `operator` mode default |
| Downgrade or lowered limit blocks a tenant's writes | Data kept, deletes always allowed, `quota.exceeded` event and UI banner; override for exceptions; reserved sessions still complete |
| Reconcile snapshot holds back vacuum on very large tenants | Per-tenant transactions with a timeout; spread over the interval; read-only; the timeout and version count are logged |
| Quota events leak usage to non-admins | Dedicated `Quota` visibility; webhook re-check through `RoleDirectory`; denied-case scenarios in specs; anonymous file-request refusals carry no figures |
| S3 clients misread `403 QuotaExceeded` as a credential error | Distinct code and message; documented in `docs/s3.md`; compatibility run with aws-cli, rclone and boto3 (task 4.6) |
| Counter rows diverge across a tenant move | `Copy` rule with checksums (phase 8) and replication (phase 9); manifest test; reconcile on the destination after cut-over |

## Migration Plan

Shard migrations `1300–1319` (after phase 9's 1290–1299), each with `SET LOCAL lock_timeout = '10s'` where it alters an existing table:
- 1300 `tenant_quotas`, `tenant_usage`, `user_usage`, `usage_snapshots` (new tables, no lock on existing ones).
- 1301 one zero row in `tenant_usage` and one fallback row in `tenant_quotas` per existing tenant (`reconciled_at` and `synced_at` null, so nothing is enforced until the first reconcile).
- 1302 copy non-null `tenants.quota_bytes` into `tenant_quotas.override_bytes` (expand; the column stays until a later contract release).
- 1303 `CREATE INDEX CONCURRENTLY versions_by_creator ON versions (tenant_id, created_by)` (non-transactional migration, as earlier concurrent indexes).

Rollout: deploy with `quotas.plans` empty (meter only), let the reconcile initialize every tenant (`reconciled_at` set, drift metric settles at zero), compare `/v1/operator/tenants` logical bytes with an ad-hoc `sum(versions.size)`, then configure plans and the fallback plan and set overrides for tenants that need them, then switch on. Rollback: remove `quotas.plans` (enforcement off, counters keep running); the tables are inert to older code. The `rustdrive migrate` DDL lockout of phase 9 applies as for any migration.

## Open Questions

1. Accept a dedicated Pyloros administrator account as the `pyloros`-mode credential until Pyloros lets a service client read entitlements, or keep `operator` mode as the default until then (recommended)?
2. Self-service purchases create user entitlements: should a `rustdrive` entitlement held personally by a tenant admin (or by any member) count as the tenant's plan, or must sales/admin grant the organization (current design)?
3. Should crypto-shredded versions (content destroyed, row kept) stop counting? Current design: they count until deleted.
4. Should members see the tenant-wide figure in `GET /v1/usage`, or only admins (current design: everyone, to explain refusals)?
5. Is a version restore at the limit right to refuse (current design: yes, it adds logical bytes), or should restores be exempt as a recovery action?
