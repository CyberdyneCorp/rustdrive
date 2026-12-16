# Proposal

Backlog item "Quotas and usage metering tied to Pyloros entitlements and billing" ([ROADMAP.md](../../../ROADMAP.md#backlog-not-scheduled)). A product change after phase 9: like `visual-refresh` and `tui-console` it extends earlier phases without a new phase row. About 3 weeks. It builds on phase 8's table manifest and phase 9's online move (usage rows move with the tenant), on phase 5's webhooks (warnings are events) and on phase 6's per-tenant credits ledger as the precedent for a per-tenant counter.

## Why

Rustdrive stores whatever its tenants upload. Nothing limits it: `tenants.quota_bytes` (migration 0002) is shown by the operator API but never set or enforced, and the only usage figure, `report usage` and `/v1/operator/usage`, sums the live blobs after deduplication, which is the operator's cost, not what a tenant has stored. An installation that sells plans through Pyloros needs each organization's plan to set its storage limit, a tenant admin needs to cap one user inside the tenant, users need to see how much they use before an upload is refused, and billing needs a durable usage history per tenant.

## What Changes

- **Plans and limits.** A configuration table maps plan names to limits (`quotas.plans.<plan>.storage_bytes`, room for more limits later). A tenant's plan is the `plan` of its organization's active Pyloros entitlement for product key `rustdrive`; no active entitlement (none, revoked, expired) means `quotas.fallback_plan`. An operator can override a tenant's limit (`rustdrive admin quota override`, audited). Billing stays in Pyloros. An installation without plans enforces nothing but still meters.
- **Plan sync.** A per-shard singleton reads each served tenant's entitlements from the Pyloros entitlement directory, caches the resolved plan and limit in the tenant's shard and never calls Pyloros on a request path. When Pyloros is unreachable the cached plan stands (fail open); reads are never affected. A tenant admin or operator can ask for an immediate re-sync. See design Q3–Q6 for what pinned Pyloros v0.1.0 does and does not allow.
- **What counts.** Every stored version, the trash included, at its logical (plaintext, pre-deduplication) size. Deleting versions, deleting files for good and emptying the trash free quota. Deduplication savings stay with the operator. Uncommitted resumable sessions reserve their declared length.
- **Per-user caps.** A tenant admin with `drive.admin.quotas` can cap a user; a version counts against the user who created it (the uploader; for file-request uploads, the request's creator).
- **Enforcement.** Every operation that adds logical bytes checks the tenant limit and the user cap atomically in its commit: simple and resumable uploads (at creation with the declared length and at completion), new versions, copies, version restores, S3 `PutObject`, `CopyObject` and multipart (per part as a fast check, at `CompleteMultipartUpload` for real), WebDAV `PUT` and `COPY`, file-request uploads. A refusal is REST/WebDAV `507 Insufficient Storage` (`quota_exceeded`), S3 `403 QuotaExceeded`, an MCP tool error, CLI exit code 7, and a failed transfer in the TUI. Reads, deletes, moves, renames, shares, trash restores and the WebDAV safe-save merge are never refused. Racing uploads never push stored plus reserved bytes over the limit.
- **Warnings.** Crossing 80 %, 95 % and 100 % of a limit writes `quota.warning` or `quota.exceeded`; falling back under 80 % writes `quota.cleared`. They reach webhooks, the change feed and the SSE stream of tenant admins (and of the user, for a user cap).
- **Accuracy.** Durable per-tenant and per-user counters change in the same transaction as the versions and sessions they count. A per-shard reconcile singleton recomputes them from the tables on a consistent snapshot, corrects drift without blocking writers and exports the drift as a metric.
- **Metering.** The reconcile singleton writes one usage snapshot per tenant and UTC day (logical, daily peak, reserved, physical, plan, limit). Tenant admins read their history at `/v1/admin/usage/snapshots`; operators read every tenant's, with physical bytes, at `/v1/operator/usage/snapshots` and `rustdrive admin usage snapshots --csv`. Pyloros has no usage ingestion endpoint, so export is through Rustdrive only.
- **Surfaces.** `GET /v1/usage` (tenant and caller), `/v1/admin/usage*` (tenant plan, per-user usage, caps, refresh, snapshots), operator API fields and snapshots, WebDAV quota properties (RFC 4331), `rustdrive usage`, `rustdrive admin quota|usage`, web usage bar, warning banner and Admin → Usage screen, TUI Home usage tile and Admin → Usage screen, OpenAPI and docs.

## Non-goals

- Billing, invoicing, prices, payment or plan purchase flows: Pyloros owns them.
- Pushing usage to Pyloros (it has no ingestion endpoint at the pinned commit) or to a billing provider.
- Limits other than storage bytes (file count, bandwidth, API rate, per-shared-drive quotas); the plan table leaves room for them.
- Counting metadata documents, comments, annotations, IPFS pins, Arweave archives, published sites or audit/event rows against the quota. IPFS and Arweave keep their own credit and pinning accounting (phase 6).
- Receiving Pyloros webhooks for entitlement changes: Pyloros v0.1.0 emits none (design Q4). A receiver is backlog, to add once Pyloros emits them.
- Soft limits with grace periods, automatic deletion or tiering of data over the limit; a tenant over its limit keeps every byte and can always delete.
- Excluding crypto-shredded versions from usage (open question 3 in design).
- Per-drive or per-folder quotas, and showing tenants the deduplicated (physical) size.

## Capabilities

### New Capabilities

- `quotas`: plans and the plan table, the tenant plan from Pyloros entitlements with fallback and fail-open, operator overrides, per-user caps, enforcement on every byte-adding operation with reservations and no overshoot, the quota error, warning levels and their events, `GET /v1/usage` and the tenant admin API.
- `usage-metering`: logical usage and what counts, per-user attribution, transactional counters, the reconcile job and its drift metric, daily snapshots and their APIs and export, usage moving with the tenant.
- `web-usage`: the web usage bar, warning banner, quota refusals in the upload queue and the Admin → Usage screen.

### Modified Capabilities

- `webhooks`: the authorization re-check at delivery covers quota events, which name no node.
- `change-feed`: read-time authorization covers quota events.
- `event-streaming`: delivery-time authorization covers quota events.
- `cli`: exit code 7 for a quota refusal; `rustdrive usage`.
- `s3-api`: the `QuotaExceeded` error.
- `webdav-api`: `507` on byte-adding requests and the RFC 4331 quota properties.
- `mcp-server`: quota refusals as tool errors.
- `tui`: quota refusals in the transfer queue and usage in the status line.
- `tui-console`: the Home usage tile and the Admin → Usage screen.
- `operator-api`: logical usage, plan and effective limit per tenant, and usage snapshots.
- `file-requests`: anonymous uploads count against the request creator and are refused without revealing usage.

## Impact

- `crates/domain`: `quota` module (plan, limit, level, scope), new event kinds and the `Quota` feed visibility, `Permission::AdminQuotas` (`drive.admin.quotas`), `ErrorCode::QuotaExceeded`.
- `crates/application`: `quota` module (charge, reserve, settle, release, levels and events), `usecases/usage/**` (usage view, caps, plan refresh, snapshots), the `quotas.plan_sync` and `usage.reconcile` singletons, ports `UsageRepo`, `QuotaRepo`, `UsageSnapshotRepo`, `EntitlementDirectory`; calls at the five version-insert sites and the three release funnels (design Q9).
- `crates/adapters/postgres`: repos, the consistent-snapshot reconcile query, manifest rules for the new tables; `crates/adapters/auth-pyloros`: the entitlement directory adapter.
- Interfaces: REST routes and OpenAPI, S3 and WebDAV error mapping, WebDAV quota properties, MCP tool errors, CLI (`usage`, exit code 7), `rustdrive admin quota|usage`, TUI (status line, Home tile, Admin → Usage), operator API.
- Migrations: shard `migrations/1300–1319` (tables, backfill of zero rows, override copy); the drop of `tenants.quota_bytes` is a later contract release ([upgrades](../../../docs/ops/upgrades.md)).
- `deploy/pyloros/setup.py` registers the `rustdrive` product and the `drive.admin.quotas` permission; `tests/pyloros/entitlements_contract.py` in `pyloros.yml`.
- `deploy/observability/metrics.yaml`, dashboards and alerts.
- Web: `UsageVM`, `UsageAdminVM`, the shell usage bar, `/admin/usage`.
- Docs: `docs/operations.md`, `docs/quotas.md` (new), `docs/api/usage.md` (new), `docs/api/webhooks.md`, `docs/api/changes.md`, `docs/s3.md`, `docs/webdav.md`, `docs/mcp.md`, `docs/cli.md`, `docs/tui.md`, `docs/ops/operator-api.md`, `docs/ops/upgrades.md`, `docs/pyloros.md`, `docs/architecture.md`, `README.md`, ROADMAP.md (backlog item and Pyloros follow-ups).
