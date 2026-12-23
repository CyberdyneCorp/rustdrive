# Rustdrive — Architecture Reference

Rustdrive is a self-hosted, Google-Drive-class file backend in Rust. RustFS stores encrypted bytes, PostgreSQL holds the file tree and metadata, and Pyloros handles identity, RBAC and ReBAC. IPFS, Arweave, S3, WebDAV, MCP, a SvelteKit web app and a Termite-based TUI sit on top as extra interfaces.

Source plan: [Rustdrive — Architecture & Delivery Plan](https://claude.ai/artifact/TLkPZ5dYiro8iNtHfM2guV) (as of 2026-12-03). This file is the in-repo copy that OpenSpec changes reference. The phase plan is in [ROADMAP.md](../ROADMAP.md).

## Decision log

| Date | Decision |
| --- | --- |
| 2026-12-03 | Pyloros is the v1 auth backend |
| 2026-12-03 | In scope: encryption on by default, change feed + webhooks, WASM upload hooks, tamper-evident audit log, publish folder as website, upload-only file requests, WebDAV |
| 2026-12-03 | Risk mitigations in the risk register are commitments, each tied to a phase |
| 2026-12-03 | The TUI is built on Termite |
| 2026-12-03 | Open questions closed with the recommended options (see Resolved questions) |
| 2026-12-03 | The web frontend is a SvelteKit (Svelte 5) app using MVVM |
| 2026-12-03 | Uploads above 64 MiB use a random DEK while streaming and dedup by tenant locator; smaller uploads keep the convergent DEK |
| 2026-12-03 | Default cipher XChaCha20-Poly1305; AES-256-GCM selectable per tenant for FIPS-aligned deployments |
| 2026-12-03 | Organization and roles are read from token claims (`org`, `orgs`, `org_roles`, `org_permissions`, verified in Pyloros 7b0b5ff); absent role claims fail closed with 503; `X-Rustdrive-Tenant` selects another org listed in `orgs` |
| 2026-12-03 | Specs name product roles `rustdrive:<role>`; Pyloros emits `<roles client id>:<role>` (role keys are prefixed with the defining client's generated ID), so the auth adapter accepts only the configured roles client's prefix and maps it (verified in phase 0 setup) |
| 2026-12-03 | `drive` declares manage, write, comment and read, because Pyloros requires every `via` destination type to define the inherited permission |
| 2026-12-03 | Folder nesting capped at 14 levels below a drive root (configurable), because Pyloros checks stop at 16 hops |
| 2026-12-03 | Cross-node authz cache invalidation ships in phase 2 (event stream, 2 s bound); the 5 s TTL is only a backstop |
| 2026-12-03 | Pre-commit hooks fail closed by default: a crash or timeout rejects the upload; a binding may opt into fail-open |
| 2026-12-03 | Spec defaults accepted: search p95 < 500 ms first page on 1M nodes; metadata doc ≤ 64 KiB; comments ≤ 10,000 chars; MCP read_file 256 KiB; blob GC grace 7 days; 10 SSE streams per user; 30 s leader failover; 10 min publish confirmation tokens |
| 2026-12-03 | Schema additions accepted: `drive_members`, `bucket_aliases`, `dav_locks`; S3 secrets sealed under the tenant KEK (SigV4 needs the secret), WebDAV app passwords hashed |
| 2026-12-03 | TUI release gate keyed on a checked-in license record (`crates/tui/TERMITE_LICENSE.md`), not an environment variable |
| 2026-12-05 | Termite is public and `MIT OR Apache-2.0` with tagged releases: the TUI release gate is dropped; `termite-tui` is pinned to tag `v0.2.0` (commit `e21df83`) and `crates/tui/TERMITE_LICENSE.md` is the license record; release builds may enable the `tui` feature |
| 2026-12-09 | Tenant sharding (phase 8): tenant-per-shard at the application level (not Citus); a catalog maps each tenant to one PostgreSQL shard, one router point hands each request its shard's services, and each shard's own residency gate refuses tenants it does not own. Phase 8 ships the fenced tenant move; the online move is phase 9 |
| 2026-12-09 | Online tenant move (phase 9): logical replication with a per-move publication filtered to the tenant (no `TRUNCATE`) and a native subscription on the destination, which stays `importing` behind the residency gate; the phase-8 fence, drain and cut-over are reused with the fence capped at 5 s (p99 target < 2 s); migrations are refused while a shard takes part in an online move; the fenced move stays as the fallback. Decisions L1–L22: [phase-9 streams](../openspec/changes/phase-9-online-tenant-move/streams.md) |
| 2026-12-11 | No upload holds a database transaction across staging or copying a blob: simple uploads stage and copy their content to their own blob key before a short commit transaction (which only checks the copy with one HEAD under the object-key lock, and copies it again in the rare case a sweep deleted it), so the tenant gate is never held for seconds and an online move's fence gets it (phase 9, L16) |
| 2026-12-12 | Decision D10 reversed by the owner (visual-refresh): the CLI renders its human output with Termite (tables, panels, colors, progress) whenever stdout is a terminal, and prints the earlier plain text otherwise; Termite stays out of the server crates and `rustdrive-client` (`cli.yml` job `termite-free`) |
| 2026-12-12 | The `tui` cargo feature is removed (tui-console K20): every `rustdrive` build has `rustdrive tui`. Phase 4c's C11 kept the feature off only to keep CLI-only builds free of Termite, which is obsolete since visual-refresh V5 links Termite into every build through `rustdrive-cli`; the server crates and `rustdrive-client` stay Termite-free (`cli.yml` job `termite-free`) |
| 2026-12-12 | The TUI is an operations console (tui-console K1–K22): Home, Files, Activity, Admin and Operator sections, gated by the caller's roles, permissions, scopes and install permissions from `GET /v1/me`. A read-only operator API (`/v1/operator/*`, off by default with `operator.enabled`) answers holders of the install permission `drive.operator.read` in the configured operator organization with the `rustdrive:admin` scope, with ids, placement, sizes and counts only, never tenant content |
| 2026-12-14 | Storage quotas and usage metering (Q1–Q20, [quotas](quotas.md)). A plan table in the configuration maps a plan name to a storage limit, and only the organization's Pyloros entitlement names a tenant's plan (a personal one is ignored); until Pyloros lets a service client read entitlements, operators record the plan. Every stored version counts at its logical size, trash included, for the tenant and for the user who uploaded it; a resumable upload reserves its declared length in the transaction that creates it, so no race passes a limit. The plan sync fails open: an outage of Pyloros never shrinks a limit. Past a limit, writes that add bytes are refused and nothing else is: 507 on REST and WebDAV, `403 QuotaExceeded` on S3, because S3 clients retry a 5xx and re-send the body |
| 2026-12-16 | Retention policies and legal holds (R1–R11 and R17–R20 of change `retention-legal-hold-worm`, [retention](retention.md)). A tenant, a drive or a folder says how long trash and old versions are kept; the nearest policy wins rule by rule, and a change that could delete sooner is previewed, confirmed and delayed (72 h). A legal hold on files, folders, drives or users keeps content from every permanent delete and from crypto-shredding: one gate in the transaction of each deletion path, database triggers behind it for a path that forgets to ask, and a CI check that every path is registered. Trash stays allowed, because it is reversible. A refusal is `409 retained` and never names the hold; placing one needs `drive.admin.legal_hold`, which the admin role does not imply. Preservation wins over erasure until a person lifts the hold. A hold is a rule in Rustdrive, not a lock in the object store: whether the second release adds WORM storage on RustFS object lock is decided after a spike |
| 2026-12-18 | Thumbnails (TH1–TH15 of change `thumbnails-previews`, [thumbnails](thumbnails.md)), accepted by the owner as recommended. One JPEG of at most 512 px per content, for JPEG, PNG, WebP and GIF; PDF's first page is a second release after a check on real files; no HEIC (patents), video, Office or SVG. Pure-Rust decoders compiled to a WebAssembly module that imports nothing, run by wasmtime (48 LTS line) inside the worker with a fresh instance per file, exact memory and time limits, and an answer checked before it is stored; a `ThumbnailRenderer` port leaves room to move it to its own process. Made on first view by a `thumbnail` job (two at a time per shard), never at upload, so there is no backfill. A thumbnail is an ordinary blob of the tenant with a random key and no dedup locator, tied to its source content, with the same access as a download, a version-based `ETag`, and none through a share link that has a download cap. One function, `drop_thumbnails`, ends it in the transaction that shreds or collects its content. Not charged to the quota; on by default, with an off switch and an audited purge |
| 2026-12-22 | AI insights (AI1–AI20 of change `ai-metadata-pipeline`, [AI insights](ai.md)), accepted by the owner as recommended. A person with write access asks for a summary, suggested labels and the text of one file; nothing is sent at upload, and nothing without a request. The model runs behind a gateway of the operator's choice, reached through the `ModelGateway` port. Off by default, and off for each organization until one of its administrators consents to that provider and its notice; changing either ends the consent. Never for files below a confidential folder. Consent, access and the file are checked again and audited before each request, and no name or identifier is in a prompt. Insights are an encrypted blob tied to the content, ended by the same function as thumbnails when the content goes. Labels are suggestions until a person accepts them. PDF and Office files are the second release, search by meaning the third, each after the owner's go or no-go |

## Guiding decisions

Each external system sits behind a port so it can be swapped or mocked.

| # | Decision | Why |
| --- | --- | --- |
| D1 | Hexagonal layout: domain → application/use cases → ports → adapters | RustFS, IPFS, Arweave, Pyloros and KMS can each be swapped or mocked |
| D2 | RustFS is the blob store, not the source of truth. Tree, versions, sharing and metadata live in PostgreSQL; Rustdrive talks to RustFS over its S3 API | RustFS is young; S3 is a stable contract that also works with MinIO, AWS S3 or a local FS |
| D3 | Content-addressed blobs with refcounts, keyed per tenant | Dedup, cheap copies and versions, a bridge to IPFS CIDs |
| D4 | One binary, several roles: `rustdrive serve --role api,s3,dav,mcp,sites,worker,hooks` | Every node is stateless; each role scales independently |
| D5 | Pyloros is the v1 auth backend (OIDC, RBAC, ReBAC, IAM). A CyberdyneAuth adapter is deferred | Pyloros' ReBAC API (check, check/bulk, lookup-resources, lookup-subjects) matches Drive sharing |
| D6 | Postgres-backed job queue and outbox (`SKIP LOCKED`); NATS JetStream optional later | No extra infra in v1; leases, retries and reliable event recording |
| D7 | IPFS through a Kubo sidecar or IPFS Cluster behind `IpfsPort` | Rust IPFS libraries lag Kubo on Bitswap, DHT and pinning |
| D8 | Encryption on by default: every blob is encrypted before it reaches RustFS, IPFS or Arweave; plaintext leaves only on an explicit publish or, where the operator and the organization both agreed, when a person has a file described by a model gateway ([AI insights](ai.md)) | Storage operators and public networks never see plaintext; enables crypto-shredding |
| D9 | Every state change writes one event in the same transaction; change feed, webhooks, SSE, cache invalidation, hooks and the audit log all consume it | One consistent record of what happened, across nodes |
| D10 | The TUI is built on Termite and ships in every build (`rustdrive tui`; the `tui` feature is gone since tui-console K20), and the CLI renders its human output with Termite (headless frames encoded as SGR text; plain text without a terminal, with `--json`, `--color never` or `NO_COLOR`). Was: "the plain CLI uses clap only"; reversed by the owner in visual-refresh (V4, V5) | Rich widgets and one look across the TUI and the CLI. Termite stays out of the server crates and `rustdrive-client`, and the plain output stays the scripts' contract, so the young dependency cannot break a server or a script |
| D11 | The web frontend is a SvelteKit 2 / Svelte 5 single-page app using MVVM | Same stack as the Pyloros console; view models hold the logic and are tested without a browser |

## High-level architecture

One Rust binary runs every role; each interface calls the same application core, which is the only path to storage, keys and Pyloros. Workers run the same use cases in the background and are the only role that talks to IPFS and Arweave.

```mermaid
flowchart LR
  subgraph Clients
    WEB[Web app]
    CLI[CLI / TUI]
    S3C[S3 clients]
    DAVC[WebDAV clients]
    AGENT[MCP agents]
  end
  subgraph Rustdrive["rustdrive binary (stateless roles)"]
    API[api: REST + SSE]
    S3[s3]
    DAV[dav]
    MCP[mcp]
    SITES[sites]
    CORE[application core]
    WORKER[worker]
    HOOKS[hook-worker]
  end
  WEB --> API
  CLI --> API
  S3C --> S3
  DAVC --> DAV
  AGENT --> MCP
  API --> CORE
  S3 --> CORE
  DAV --> CORE
  MCP --> CORE
  WORKER --> CORE
  CORE --> PG[(PostgreSQL)]
  CORE --> RUSTFS[(RustFS)]
  CORE --> PYL[Pyloros]
  CORE --> KMS[KMS]
  CORE --> HOOKS
  WORKER --> IPFS[IPFS Kubo / Cluster]
  WORKER --> AR[Arweave]
  SITES --> RUSTFS
```

## Workspace layout (Cargo)

```text
rustdrive/
  crates/
    domain/            # entities, value objects, policies — no I/O
    application/       # use cases + ports: BlobStore, Kms, MetadataRepo, AuthPort, AuthzPort,
                       #   IpfsPort, ArweavePort, JobQueue, EventBus, HookRunner, AuditLog
    crypto/            # segmented AEAD format, key wrapping, convergent key derivation
    adapters/
      postgres/        # sqlx repos, job queue, outbox, audit chain
      rustfs/          # aws-sdk-s3 / object_store BlobStore
      kms/             # vault-transit, aws-kms, local-file
      auth-pyloros/    # JWKS verify, ReBAC client
      clamav/          # clamd INSTREAM VirusScanPort (file-request quarantine)
      ipfs-kubo/
      arweave/
      hooks-wasmtime/  # host side of the hook WIT world
    interfaces/
      http/            # axum REST + SSE + OpenAPI (utoipa)
      s3/              # s3s facade
      webdav/          # dav-server facade
      mcp/             # rmcp server
      sites/           # static site serving
    bin/rustdrive/     # serve --role ..., migrate, admin (audit verify, keys rotate)
    hook-worker/       # isolated wasmtime host process
    cli/               # clap CLI; human output styled with Termite (D10, reversed)
    tui/               # Termite console (every build has `rustdrive tui`)
    client/            # OpenAPI-generated client shared by CLI, TUI, tests
  wit/rustdrive-hooks.wit
  examples/hooks/      # exif-extractor, pdf-text, reject-executables
  migrations/
  openspec/
  web/                 # SvelteKit app (MVVM)
  deploy/              # compose.yaml (pg, rustfs x4, kubo, pyloros, vault-dev, clamav), helm/
```

### Core crates

| Concern | Crate |
| --- | --- |
| HTTP | axum, tower, tower-http |
| Database | sqlx (Postgres, compile-time checked queries) |
| Blob I/O | aws-sdk-s3 or object_store |
| Encryption | RustCrypto aes-gcm / chacha20poly1305 with aead::stream, hkdf, hmac, zeroize |
| S3 server | s3s (the S3 layer RustFS itself uses) |
| WebDAV | dav-server with a custom filesystem and Postgres-backed locks |
| MCP | rmcp (official Rust MCP SDK) |
| WASM hooks | wasmtime (component model, fuel, epoch interruption, resource limiter) |
| Auth | jsonwebtoken + JWKS cache, openidconnect for the device flow |
| Webhook signing | Standard Webhooks (HMAC-SHA256) via hmac, sha2 |
| OpenAPI | utoipa + utoipa-swagger-ui |
| CLI | clap, termite (package `termite-tui`, the same pinned revision as the TUI) |
| TUI | termite (package termite-tui, pinned git revision) |
| IPFS | cid, multihash, reqwest → Kubo RPC |
| Hashing and chunking | sha2, blake3, fastcdc |
| Cache | moka, Redis optional |
| Observability | tracing, tracing-opentelemetry, metrics + Prometheus, sentry |

## Data model (PostgreSQL)

PostgreSQL is the source of truth for everything except file bytes; blobs hold only encrypted locators and wrapped keys.

```sql
tenants(id, name, auth_org_id, quota_bytes, kek_ref, convergence_secret_ref)
        -- quota_bytes: no longer read, replaced by tenant_quotas.override_bytes
tenant_quotas(tenant_id, plan, plan_status, plan_limit_bytes, entitlement_id, synced_at,
              sync_error, override_bytes, override_reason, ...)   -- cached plan and override
tenant_usage(tenant_id, logical_bytes, reserved_bytes, peak_bytes, level, reconciled_at)
user_usage(tenant_id, subject_id, logical_bytes, reserved_bytes, cap_bytes, level)
      -- counters changed in the transaction of each version and upload session
usage_snapshots(tenant_id, day, logical_bytes, peak_bytes, reserved_bytes, physical_bytes,
                versions, plan, limit_bytes, taken_at)
tenant_retention(tenant_id, active_holds, has_retention)
      -- read first by every deletion; also the lock that orders deletions and holds
retention_policies(id, tenant_id, node_id, revision, trash_days, trash_forever,
                   version_keep_last, version_keep_days, effective_at, created_by,
                   cancelled_by, cancelled_at)   -- node_id null: the tenant's; revisions, never edited
legal_holds(id, tenant_id, name, reason, placed_by, placed_at, released_by, released_at,
            release_reason)                      -- lifted once, never deleted
legal_hold_targets(id, tenant_id, hold_id, kind: file|folder|drive|user, node_id, subject_id,
                   derived, added_by, added_at)  -- derived: moved out of a held folder
drives(id, tenant_id, kind: personal|shared, name, owner_id)
nodes(id, drive_id, parent_id, kind: file|folder|shortcut, name, mime,
      current_version_id, size, starred_by[], trashed_at, trashed_by,
      created_by, created_at, updated_at, etag, confidential bool)
      -- unique(parent_id, name) where trashed_at is null; ltree path for subtree queries
versions(id, node_id, blob_id, size, mime, created_by, created_at, label, keep_forever)
blobs(id, tenant_id, locator, size, rustfs_key, refcount, wrapped_dek, key_version,
      cipher, segment_size, ipfs_cid, ipfs_pin_state, arweave_tx, arweave_state)
thumbnails(tenant_id, source_blob_id, size, state: ready|refused|failed, blob_id, width, height,
           reason, decoder_version, retry_at, created_at)
      -- one per content and size; the picture is a blob of its own (random key, no locator);
      -- foreign keys without cascade, ended only by drop_thumbnails; a pending one is a job
tenant_ai(tenant_id, provider_id, notice_sha256, consented_by, consented_at, withdrawn_by,
          withdrawn_at, lapsed_at)               -- consent to one provider and notice
ai_insights(tenant_id, source_blob_id, state: ready|refused|failed|waiting, reason, blob_id,
            pipeline_version, provider_id, models[], truncated, input_tokens, output_tokens,
            retry_at, node_id, version_id, requested_by, created_at)
      -- one per content; the document is a blob of its own (random key, no locator); foreign
      -- keys without cascade, ended only by drop_insights; the request is kept only while waiting; no content in the row
ai_usage(tenant_id, day, files, input_tokens, output_tokens)
metadata(node_id, namespace, doc JSONB, schema_id, updated_by, updated_at)   -- GIN index
metadata_schemas(id, tenant_id, namespace, json_schema, version)
annotations(id, node_id, version_id, anchor JSONB, body JSONB, author_id, created_at, resolved_at)
comments(id, node_id, thread_id, parent_id, author_id, body, anchor JSONB, resolved)
share_links(id, node_id, token_hash, role, expires_at, password_hash, max_downloads, created_by)
file_requests(id, folder_id, token_hash, title, instructions, max_file_size, max_files,
              allowed_mime[], require_sign_in, expires_at, closed_at, created_by)
labels(id, tenant_id, name, color) / node_labels(node_id, label_id)
access_keys(id, user_id, kind: s3|webdav, key_id, secret, scopes, root_node_id, expires_at, last_used_at)
events(seq BIGSERIAL, tenant_id, drive_id, node_id, actor_id, kind, payload, at)  -- outbox + change log
webhook_subscriptions(id, owner_id, target_url, secret_sealed, filter JSONB, active, failure_count)
webhook_deliveries(id, subscription_id, event_seq, attempt, status, response_code, next_attempt_at)
hook_components(id, tenant_id, name, version, wasm_sha256, wit_version, staged, created_by)
hook_bindings(id, tenant_id, component_id, trigger: pre_commit|post_commit, filter JSONB, enabled, priority)
hook_runs(id, binding_id, version_id, outcome, fuel_used, duration_ms, error)
sites(id, folder_id, slug, target: rustdrive|ipfs|arweave, snapshot_id, ipns_key_ref,
      ipfs_root_cid, arweave_manifest_tx, custom_domain, published_by, published_at)
audit_log(tenant_id, seq, prev_hash, entry_hash, actor_id, action, target, payload, at)  -- INSERT-only
audit_checkpoints(tenant_id, seq, entry_hash, signature, arweave_tx, at)
jobs(id, kind, payload, run_at, attempts, locked_by, locked_until, state)
```

Metadata is namespaced JSONB per file or folder (`ai.summary`, `legal.contract`, `hook.<name>`), optionally validated against a registered JSON Schema. It is queried with a small filter language compiled to JSONB/GIN, e.g. `metadata.legal.contract.status = "signed" AND label:finance`.

Annotations are separate rows with a typed anchor, so they survive new versions:

```json
{"type":"text_range","start":120,"end":188}
{"type":"bbox","page":3,"x":0.12,"y":0.40,"w":0.2,"h":0.05}
{"type":"time_range","start_ms":61000,"end_ms":64500}
```

## Authentication & authorization (Pyloros)

Rustdrive is an OAuth resource server for Pyloros: coarse product roles come from token claims, and per-file sharing is a Pyloros ReBAC graph that Rustdrive alone writes.

### Authentication

- Access tokens are verified locally against Pyloros' JWKS (cached): `aud`, scopes, expiry; introspection as fallback.
- Claims used: `org` (primary organization, the default tenant), `orgs` (memberships; `X-Rustdrive-Tenant` may select one), `org_roles` / `org_permissions` (roles and permissions per organization), `roles` / `permissions` (global). Pyloros omits role claims when its IAM lookup fails, so absent role claims mean "unknown" and Rustdrive answers 503, never "no roles".
- CLI and TUI sign in with the device authorization grant (RFC 8628).
- MCP clients use dynamic client registration + PKCE + resource-bound tokens (RFC 9728/8707).
- S3 clients use SigV4 access keys; WebDAV clients use app passwords over TLS. Both are issued by Rustdrive per user, scoped (read-only or one folder), revocable, and mapped to the Pyloros identity. Every request still goes through ReBAC.

### RBAC (product level)

Roles `rustdrive:admin`, `rustdrive:member`, `rustdrive:guest`. On the wire Pyloros emits them as `<roles client id>:admin` and so on; the auth adapter maps them back and ignores roles from other clients. Permissions such as `drive.create_shared`, `drive.admin.audit`, `hooks.manage`, `site.publish`, `storage.pin_ipfs`, `storage.arweave_upload`, `webhooks.manage`; these can be tied to Pyloros entitlements.

### ReBAC model (per file and folder)

```json
{
  "types": {
    "group": {
      "relations":   {"member": ["user"]},
      "permissions": {"member": [{"relation": "member"}]}
    },
    "drive": {
      "relations": {"organizer": ["user"], "member": ["user"], "member_group": ["group"], "org": ["organization"]},
      "permissions": {
        "manage": [{"relation": "organizer"}],
        "write":  [{"relation": "organizer"}],
        "comment":[{"relation": "organizer"}],
        "read":   [{"relation": "organizer"}, {"relation": "member"},
                   {"via": "member_group", "permission": "member"}, {"via": "org", "permission": "member"}]
      }
    },
    "folder": {
      "relations": {
        "parent": ["folder", "drive"],
        "owner": ["user"], "editor": ["user"], "commenter": ["user"], "viewer": ["user"],
        "editor_group": ["group"], "viewer_group": ["group"], "viewer_org": ["organization"]
      },
      "permissions": {
        "manage":  [{"relation": "owner"}, {"via": "parent", "permission": "manage"}],
        "write":   [{"relation": "owner"}, {"relation": "editor"},
                    {"via": "editor_group", "permission": "member"}, {"via": "parent", "permission": "write"}],
        "comment": [{"relation": "owner"}, {"relation": "editor"}, {"relation": "commenter"},
                    {"via": "editor_group", "permission": "member"}, {"via": "parent", "permission": "comment"}],
        "read":    [{"relation": "owner"}, {"relation": "editor"}, {"relation": "commenter"}, {"relation": "viewer"},
                    {"via": "editor_group", "permission": "member"}, {"via": "viewer_group", "permission": "member"},
                    {"via": "viewer_org", "permission": "member"}, {"via": "parent", "permission": "read"}]
      }
    },
    "file": { "...": "same relations and permissions as folder; parent: [folder, drive]" }
  }
}
```

Pyloros model rules (verified at commit 7b0b5ff):
- Every object type a `via` relation can point to must declare the inherited permission, so `drive` declares `manage`, `write`, `comment` and `read` even though members only get `read`.
- `organization` is built in; its only permission is `member`.
- A check stops after 16 hops or 1,024 work units and returns 503 (undetermined), never a denial. The longest Rustdrive path is file → folders → drive → group or org, so folders nest at most 14 levels below a drive root.
- Limits: `check/bulk` 100 items, relationship write batches 100 operations, `lookup-resources` pages of up to 1,000. A lookup answers 503 instead of a partial list once its walk passes 16 hops, 10,000 reached objects or 20,000 relationship rows; one membership of a drive with more than 10,000 nodes exhausts it, so listings never rely on it.

### How checks are used

- Single object: `POST /rebac/check`, cached up to 5 s, dropped on the writing node immediately and on every other node within 2 s from the event stream.
- Folder listing: page children from Postgres, then `check/bulk` requests of 25 for the page's children.
- Shared with me: a local `share_index` projection of every direct grant (to users, groups and the organization), updated in the same transaction as the outbox entry that writes the relationship to Pyloros. The listing reads the rows of the caller, their groups and their organization (at most 10,000 per request, then `truncated`) and confirms each page with `check/bulk`.
- Search: filter candidates in Postgres, then `check/bulk` as many as the page needs.
- Moves: rewrite one `parent` relationship; inheritance follows. A move that would exceed the nesting cap is refused.
- Share links and file requests: not in the graph. A token resolves locally to node, role and constraints, valid for that subtree only.

### Pyloros setup (phases 0 and 2)

Scripted with the `cyberauth` CLI so every environment is reproducible:

1. Register protected resources `/api` and `/mcp`, and scopes `rustdrive:read|write|share|admin`.
2. Register an OIDC web client, a public device-flow client for CLI/TUI, and a confidential service client with `rebac:manage`, `rebac:check`, `rebac:read`, `roles:read`.
3. Create the role catalog.
4. Install the model with `PUT /api/v1/clients/me/rebac/model`.

## Encryption on by default

Every blob is encrypted by Rustdrive before it reaches RustFS, and the same ciphertext is what goes to IPFS or Arweave. Plaintext leaves only through an authorized download or an explicit publish that needs `site.publish` or a storage permission plus a confirmation, or to the model gateway when a person asks for a file's [AI insights](ai.md) and the organization consented.

### Key hierarchy

```text
KMS master key (Vault Transit / AWS KMS / local file for dev)
  └─ tenant KEK (wrapped by master, rotatable)
       └─ per-blob DEK (256-bit, stored wrapped in blobs.wrapped_dek)
```

- Default, convergent within a tenant: `DEK = HKDF(tenant convergence secret, SHA-256 of plaintext)`. Identical files dedup inside one tenant, never across tenants. Older simple-upload blobs have object keys `HMAC(tenant secret, SHA-256)`; every upload now copies its content to its own key (`t/{tenant}/u{random}`), so the copy runs outside the commit transaction. Either way names don't reveal content hashes.
- Large uploads (above the 64 MiB spool threshold): the plaintext hash is unknown until the last byte, so the blob is encrypted with a random DEK while streaming. Dedup still works: on commit, an existing tenant locator wins and the staged copy is dropped; otherwise the staged blob is kept with its random DEK wrapped.
- Confidential folders: a random DEK per version. No dedup, and nobody can confirm a guessed file's presence from storage.

### Format

Segmented AEAD (XChaCha20-Poly1305 by default, AES-256-GCM per tenant; STREAM construction, 1 MiB segments, nonce = prefix + segment counter + last-segment flag) with a header naming version, cipher and key version. Segments allow Range requests without decrypting the whole file.

### Consequences

- Downloads stream through Rustdrive nodes and are decrypted there. RustFS presigned URLs are used only for published plaintext site assets.
- Thumbnails, indexing, WASM hooks and MCP reads decrypt in memory on worker nodes. Server-blind end-to-end folders are a later option and would disable those features per folder.
- Key rotation re-wraps DEKs only: `rustdrive admin keys rotate`.
- Crypto-shredding: destroying a DEK or tenant KEK makes the data unreadable everywhere, including IPFS and Arweave copies. This is the answer to erasure requests on permanent storage. It is refused while a legal hold keeps the content.
- Sharing an encrypted IPFS or Arweave copy outside Rustdrive (a key capsule wrapped for the recipient) is a later phase.

## Events: change feed, SSE and webhooks

Every use case writes its event to `events` in the same transaction as the state change; sync clients, the TUI, webhooks and the audit log each read that stream with their own cursor.

### Change feed

- `GET /v1/changes/start-cursor`, then `GET /v1/changes?cursor=&drive=&pageSize=` returns ordered events plus `next_cursor`. Clients persist the cursor and resume after disconnects.
- `GET /v1/changes/watch` pushes the same events live over SSE (WebSocket optional).
- Events are filtered by authz at read time: a client sees only events for nodes it can read now. Events carry IDs and changed fields, never file content.
- Events are kept N days (configurable). An older cursor gets `410 Gone` and the client does a full resync.

### Webhooks

- `POST /v1/webhooks {target_url, filter: {drives, folders (subtree), kinds, mime}}`.
- The delivery worker re-checks that the subscription owner can still read the node, then POSTs a payload signed per the Standard Webhooks spec (`webhook-id`, `webhook-timestamp`, `webhook-signature`, HMAC-SHA256).
- At-least-once delivery, exponential backoff for 24 h, auto-disable after sustained failure, manual replay (`POST /v1/webhooks/{id}/replay?from=`), and a delivery log in the API.
- SSRF protection: HTTPS only, resolve then connect, block private, link-local and metadata IP ranges, optional per-tenant egress allowlist, 10 s timeout, 1 MiB max response read.

### Event kinds

`file.created|updated|moved|renamed|trashed|restored|deleted`, `version.created`, `permission.added|removed`, `link.created|revoked`, `metadata.updated`, `annotation.*`, `comment.*`, `file_request.upload_received`, `hook.completed|failed`, `ipfs.pinned`, `arweave.confirmed`, `site.published`, `quota.warning|exceeded|cleared`.

The quota events belong to no file: they reach holders of `drive.admin.quotas`, and the user a cap event names. `quota.plan_changed`, `quota.override_set`, `quota.cap_set` and `usage.corrected` stay out of the feed and of webhooks; the first three are audited. `retention.policy_changed`, `retention.refused` and `legal_hold.placed|changed|released` are audited and stay out of both, so a hold is not given away ([retention](retention.md#who-learns-about-a-hold)). `ai.content_sent`, `ai.consent_changed` and `ai.purged` are audited and stay out of both too.

## WebAssembly upload hooks

Tenants plug custom processing into uploads as WebAssembly components, run like Pyloros hooks: in an isolated worker process, with network access only through an egress proxy.

### Triggers

- **pre-commit** (synchronous, 2 s budget): runs before a new version becomes visible. It can accept, reject (reason shown to the uploader) or add metadata and labels. Used for policy: block executables, enforce naming, require metadata.
- **post-commit** (background job): runs after commit. It can write metadata in its own namespace, add annotations and labels, and emit custom events. Used for extraction: EXIF, PDF text, invoice fields, AI calls through the proxy.

### WIT world sketch (`rustdrive:hooks@0.1`)

```wit
interface types {
  record file-info { node-id: string, version-id: string, name: string, mime: string, size: u64, path: string }
  variant verdict { accept, reject(string) }
}
interface host {
  read-chunk: func(offset: u64, len: u32) -> result<list<u8>, string>;   // decrypted bytes, bounded
  get-metadata: func(namespace: string) -> option<string>;
  set-metadata: func(doc-json: string) -> result<_, string>;             // own namespace only
  add-label: func(name: string) -> result<_, string>;
  add-annotation: func(anchor-json: string, body-json: string) -> result<_, string>;
  http-fetch: func(req: request) -> result<response, string>;            // via egress proxy, allowlist
  log: func(level: u8, msg: string);
}
world upload-hook {
  import host;
  export pre-commit: func(file: types.file-info) -> types.verdict;
  export post-commit: func(file: types.file-info) -> result<_, string>;
}
```

### Isolation and limits

A separate hook-worker process, so a crash can't take down the API. Wasmtime fuel plus epoch deadline, a memory limit (e.g. 64 MiB), no WASI filesystem, no sockets except host `http-fetch` through the egress proxy, and a cap on bytes read per run.

### Lifecycle

1. Upload the component; Rustdrive validates its WIT version.
2. Stage it and test against a sample file: `POST /v1/hooks/{id}/test`.
3. Bind it with a filter (folder subtree, mime, size) and a priority.
4. Enable. Components are versioned; rollback means rebinding the previous version.

Installing hooks needs `hooks.manage` and is audited. Hooks see plaintext, so only tenant admins install them.

## Storage pipelines & horizontal scale

Any node can serve any request: upload state lives in Postgres and RustFS multipart, and background work is claimed from a Postgres queue with leases.

### Upload

1. Client creates an upload, which reserves its length against the tenant's limit and the user's cap (507 when it does not fit), and sends tus chunks to any API node.
2. The node hashes the plaintext (SHA-256, optionally CIDv1) and encrypts it segment by segment into a RustFS multipart upload under a staging key.
3. Pre-commit hooks run.
4. If the tenant locator already exists, staging is dropped (dedup); otherwise it moves to the content key.
5. One transaction writes blobs, versions, nodes, usage counters, events and audit.
6. Jobs are queued: virus scan, indexing, post-commit hooks, optional IPFS/Arweave.

### Download

Authz check → stream from RustFS → decrypt → client, with segment-aligned Range support.

### Scale

- Stateless roles behind a load balancer; uploads resume on any node.
- Streaming roles (api, dav, s3) do the crypto: backpressured streaming with no full buffering, bytes/s tracked per node, scaled horizontally.
- RustFS runs distributed and erasure-coded (4+ nodes), scaled independently.
- PostgreSQL: a primary with an optional streaming replica, connected directly (no PgBouncer: singleton and job-kind advisory locks and `LISTEN` need session-level connections, phase 7 decision S7); listings and metadata reads may use the replica, with read-your-writes through `X-Rustdrive-Consistency` LSN tokens. Phase 8 shards tenants across several such clusters, each tenant on exactly one, with a small catalog database mapping tenants to shards ([phase-8-tenant-sharding](../openspec/changes/phase-8-tenant-sharding/design.md)).
- Workers: `SKIP LOCKED` claims with leases and heartbeats, idempotent handlers, per-kind concurrency limits, a dead-letter state.
- Cross-node events: events → `LISTEN/NOTIFY` wake-ups in v1 (NATS later) → cache invalidation, SSE, webhooks.
- Singleton tasks (trash purge, version pruning, blob GC, audit chain writer, checkpoints, plan sync, usage reconcile) via Postgres advisory-lock leader election.
- Blob GC is two-phase: refcount 0 → grace period → delete.

### Tenant sharding (phase 8)

Each tenant lives on exactly one PostgreSQL shard; RustFS, Pyloros, IPFS, Arweave and the KMS are shared. A catalog database (schema `rustdrive_catalog`, in shard `s0`'s database for single-database installs) maps tenants to shards and holds the routing keys of tenant-less entry points (share-link and file-request token hashes, access key IDs, site slugs).

```text
request → authenticate → TenantDirectory (catalog, cached) → TenantRouter::services(tenant)
        → use case (unchanged) → every begin() enters the tenant gate on that shard
```

- **One router point**: `TenantRouter` (`application/src/tenancy/router.rs`) is the only code that maps a tenant to a shard. Interfaces hold the router, not a `Services`, so a path that skips routing does not compile.
- **The shard decides**: `tenant_residency` and `rustdrive_enter_tenant` (migrations 1105–1106) let an `active` tenant in, make a `fenced` (moving) one read-only, and refuse any other (`tenant_not_here`, retried once after the placement is re-read). A stale catalog or cache can only cost a retry, never reach another tenant's data.
- **Isolation of failures**: a shard that is down or behind gives its tenants 503 `shard_unavailable`; other shards keep serving.
- **Moves**: a fenced move copies a tenant between shards with its event numbers, audit chain and anchors unchanged, verifies, and cuts over; writes get 503 `tenant_moving` meanwhile.
- **Online moves** (phase 9): logical replication copies and streams the tenant while it writes, so the fence shrinks to seconds; the fenced move is the fallback where shards lack the replication prerequisites ([phase-9-online-tenant-move](../openspec/changes/phase-9-online-tenant-move/design.md)). Each move publishes only the tenant's rows of the manifest's copied tables (no `TRUNCATE`) to a subscription on the destination, which stays `importing` behind its residency gate; each shard records its part in `move_replication`, which locks out migrations and the departed purge; replica-only triggers mark replicated events `moved_in` and log applied rows for the verification under the fence; the replication role reads only the published tables, over TLS `verify-full`, with credentials on mover nodes only ([online moves](ops/sharding/online-moves.md)).

- **Operator reads** (tui-console): a read-only operator API, `/v1/operator/*`, off unless `operator.enabled`, answers the install's overview, shards with this node's readiness probe, tenant placements and sizes, moves with their server-sequenced steps, usage and job backlogs. Fan-out reports ask every shard with a 5 s timeout and name the shards that did not answer in `shardsFailed`, so a partial answer is never shown as complete. Only holders of `drive.operator.read` in the configured operator organization, with the `rustdrive:admin` scope, are answered; answers carry ids, placement, sizes and counts, never tenant content ([operator API](ops/operator-api.md)). The TUI's Operator section reads it.

Topology and operations: [ops/sharding](ops/sharding/README.md); decisions T1–T26: [phase-8 streams](../openspec/changes/phase-8-tenant-sharding/streams.md).

### Load-test targets (k6 or goose)

| Target | Value |
| --- | --- |
| p99 folder listing | < 150 ms |
| Resumable upload | 5 GB, survives node restart |
| Aggregate encrypted download, 3 nodes | ≥ 500 MB/s |

## Decentralized storage & publishing

IPFS pins and Arweave uploads carry ciphertext by default; plaintext reaches them only through an explicit publish.

### IPFS

- Each node can run a Kubo sidecar, or all nodes share an IPFS Cluster. With several nodes the cluster is required, so pin state is replicated.
- Pin job: stream ciphertext from RustFS → `kubo add --cid-version=1 --raw-leaves` → verify the CID → `pin add`; optionally a remote Pinning Service API too.

### Arweave

- The job builds an ANS-104 data item (tags: `Content-Type`, `App-Name: Rustdrive`, `Encrypted: true`, `Cipher`, `Key-Version`), signs it with the tenant's key from the secret store, uploads via Turbo or a bundler, polls until confirmed, and records `tx_id`.
- A cost estimate is shown first; uploads need `storage.arweave_upload` and credits.
- Anchor-only mode writes just the SHA-256 and metadata as proof of existence.
- Rust ANS-104 tooling is thin: evaluate crates in a spike, otherwise implement against reference vectors.

### Publish a folder as a website

`POST /v1/folders/{id}/site {target, slug, custom_domain?, spa_fallback?}` freezes an immutable snapshot of the folder; republishing makes a new snapshot. Unpublishing removes the Rustdrive or IPNS pointer; Arweave content stays.

| Target | How it is served | Revocable |
| --- | --- | --- |
| rustdrive | sites role at `https://<slug>.<sites-domain>`, a separate registrable domain: no auth cookies, strict CSP, no listings unless enabled | Yes |
| ipfs | Plaintext UnixFS DAG pinned, an IPNS key per site, DNSLink for custom domains | Pointer only |
| arweave | Path manifest (index + fallback), optional ArNS name | No, permanent |

Publishing needs `site.publish` on the folder and an explicit confirmation that lists the file count and says the content becomes public (and permanent on Arweave).

## Sharing extras

Beyond user, group and org sharing, Rustdrive offers share links and upload-only file requests, both resolved locally from a hashed token.

- **Share links**: view, comment or edit role, with optional expiry, password and download cap.
- **Upload-only file requests**: `POST /v1/folders/{id}/requests {title, instructions, max_file_size, max_files, allowed_mime, require_sign_in, expires_at}` returns a link `https://drive/r/{token}`.
  - Uploaders can only upload: no listing, reading or overwriting. Each upload lands in a per-uploader subfolder (name or email + date) inside the target folder.
  - Anonymous uploads get per-IP and per-token rate limits, a total size cap, a ClamAV virus scan and the pre-commit hooks before the owner sees the file.
  - The owner gets `file_request.upload_received` events in the feed, webhooks and TUI notifications.

## Interfaces

Seven interfaces share one application core, so every write gets the same authz, encryption, versions, events and hooks.

### REST API (Drive v3-shaped)

Conventions: cursor pagination, `fields=` partial responses, ETags + `If-Match`, `Idempotency-Key` on POSTs, RFC 9457 problem+json errors, OpenAPI generated from code (utoipa) and checked in CI.

```text
# Files & folders
POST   /v1/files                       simple upload (≤ 32 MiB) or create folder/shortcut
POST   /v1/uploads                     start resumable upload (tus 1.0)
PATCH  /v1/uploads/{id}                upload chunk;  HEAD → offset
GET    /v1/files/{id}                  metadata;  ?fields=
GET    /v1/files/{id}/content          download, Range, ETag/If-None-Match
GET    /v1/files?parent=&q=&orderBy=&pageToken=   list/search
PATCH  /v1/files/{id}                  rename / move / star / description
POST   /v1/files/{id}/copy
POST   /v1/files/{id}/trash  |  /restore
DELETE /v1/files/{id}                  permanent delete (manage only)
DELETE /v1/trash                       empty trash
POST   /v1/files/archive               zip download of a selection/folder (async job)

# Versions
GET    /v1/files/{id}/versions   GET/PATCH/DELETE /v1/files/{id}/versions/{vid}
POST   /v1/files/{id}/versions/{vid}/restore

# Sharing
GET/POST        /v1/files/{id}/permissions       user | group | org, role
PATCH/DELETE    /v1/files/{id}/permissions/{pid}
POST            /v1/files/{id}/transfer-ownership
POST/GET/DELETE /v1/files/{id}/links             share links
GET             /v1/s/{token}                    share link resolution
POST/GET/PATCH/DELETE /v1/folders/{id}/requests  file requests;  POST /v1/r/{token}/uploads
GET             /v1/shared-with-me

# Metadata, annotations, comments
GET/PUT/PATCH/DELETE  /v1/files/{id}/metadata/{namespace}
POST/GET              /v1/metadata-schemas
GET/POST/PATCH/DELETE /v1/files/{id}/annotations[/{aid}]
GET/POST/PATCH/DELETE /v1/files/{id}/comments[/{cid}]

# Events
GET /v1/changes/start-cursor   GET /v1/changes?cursor=   GET /v1/changes/watch (SSE)
GET/POST/PATCH/DELETE /v1/webhooks[/{id}]   GET /v1/webhooks/{id}/deliveries   POST /v1/webhooks/{id}/replay

# Hooks
POST/GET /v1/hooks   POST /v1/hooks/{id}/test   GET/POST/PATCH/DELETE /v1/hook-bindings[/{id}]   GET /v1/hooks/{id}/runs

# Decentralized storage & sites
POST/DELETE /v1/files/{id}/ipfs/pin   POST /v1/files/{id}/arweave   GET /v1/files/{id}/storage
POST/GET/DELETE /v1/folders/{id}/site

# Access keys, drives, admin
POST/GET/DELETE /v1/access-keys        S3 keys and WebDAV app passwords
GET/POST /v1/drives   GET /v1/usage
GET /v1/admin/audit   POST /v1/admin/audit/verify
```

### S3-compatible API (s3s)

- Bucket = drive (plus optional bucket aliases for folders); key = path. `ListObjectsV2` with prefix and delimiter maps onto the folder tree.
- Get, Put, Head, Delete, Copy, multipart upload; tagging → `s3.tags`, user metadata → `s3.meta`.
- Validated with a ceph/s3-tests subset plus rclone, aws-cli and mc.

### WebDAV (dav-server, at `/dav`)

- Class 1 + 2 (LOCK/UNLOCK) so macOS Finder, Windows Explorer, davfs2 and rclone can mount it. Locks live in Postgres so they hold across nodes.
- App passwords, optionally scoped to one folder or read-only. Each PUT is a new version; dead properties map to `dav.props` metadata.
- Tested with litmus plus manual Finder and Explorer checks.

### MCP server (rmcp, streamable HTTP at `/mcp`)

- Tools: `search_files`, `list_folder`, `read_file` (text, size-limited, chunked), `get_metadata`, `set_metadata`, `annotate`, `upload_file`, `move`, `share`, `create_share_link`, `create_file_request`, `get_changes`, `pin_to_ipfs`, `archive_to_arweave`, `publish_site`.
- Resources: `rustdrive://file/{id}`, `rustdrive://folder/{id}`.
- Deleting, public sharing, Arweave and publishing tools are annotated as destructive; token scopes decide what an agent can do.

### CLI

clap, with human output styled by Termite on a terminal (D10, reversed in visual-refresh; [cli.md](cli.md#colors-and-styling)): `login` (device flow), `ls`, `cp`, `mv`, `rm`, `share`, `link`, `request`, `meta`, `pin`, `arweave`, `publish`, `hooks`, `webhooks`, `changes --follow`, `sync <local> <remote>`, `audit verify`, with `--json` output for scripts.

### TUI on Termite

`rustdrive tui` is built on Termite: a Rust TUI runtime with a retained, keyed-node view model, Textual-8-level widgets (trees, tables, forms, Markdown, logs, charts, modals, command palette), timers and workers, themes, and a browser transport.

| Screen | Termite building blocks |
| --- | --- |
| Console shell: section tabs, sidebar, sub-tabs, help overlay, toasts | Tab track with a transition, rows and labels with stylesheet classes, layers, mouse hits by node key |
| Home dashboard: recent files, throughput, activity, jobs, keys, install, alerts | Panels, sparklines and meters, each tile loaded on its own worker |
| Two-pane browser (local ↔ remote), vim keys | Tree + table, scoped shortcuts, focus routing |
| Upload/download queue with progress | Workers + progress/table, live updates from `/v1/changes/watch` |
| Preview: text, Markdown, images, metadata JSON, annotations | Markdown, rich text, image view (graphics protocol or half-block cells) |
| Share dialog, link and file-request forms | Modal screens + forms |
| Search (`/`) and command palette (`:`) | Command discovery + input |
| Activity feed and notifications | Log widget fed by the change feed (SSE, polling fallback) |
| Admin: jobs, keys, groups, audit, egress, webhooks, hooks, credits, IPFS, buckets, access keys, sites | Paged tables, forms with inline errors, typed confirmations, timers for polling |
| Operator: overview, shards, tenants, moves, usage, jobs | Cards, paged tables, step tracks, bar charts |

Rules: views are pure functions of an app state struct (`fn view(&State) -> Node`); all I/O goes through the shared client crate on Termite workers; a timer tick drives polling, which runs only for the visible screen, one request at a time, with backoff and `Retry-After`; UI tests use Termite's replay and styled-frame snapshots in CI. Termite's browser transport is a later option for a web admin console. Details: [tui.md](tui.md).

### Web frontend (SvelteKit, MVVM)

The web app is a SvelteKit 2 / Svelte 5 single-page app in `web/`, built as MVVM: views only render and bind, view models hold the screen logic and are tested without a browser.

| Layer | What it holds | Rules |
| --- | --- | --- |
| Model | API client generated from Rustdrive's OpenAPI (openapi-typescript + openapi-fetch), domain types, services: AuthService, UploadService (wraps tus-js-client), ChangeFeed (SSE) | Plain TypeScript, no Svelte imports |
| ViewModel | One class per screen in a `*.svelte.ts` file using runes (`$state`, `$derived`): screen state, commands (upload, move, share), loading and error state | Gets services through injected interfaces; never touches the DOM |
| View | `.svelte` components bound to one ViewModel | No fetch calls and no business rules: bindings and events only |

```text
web/src/lib/
  models/        # generated API client, types, services
  viewmodels/    # DriveBrowserVM.svelte.ts, ShareDialogVM.svelte.ts, ...
  views/         # .svelte components
  di.ts          # wires services into view models
web/src/routes/  # thin pages: create the ViewModel, render the View
```

Screens: drive browser, upload queue, preview with metadata editor and annotations, sharing, public pages (share-link viewer, file-request upload page), versions and activity, settings (S3 keys, WebDAV app passwords, webhooks), admin (hooks, audit, publishing, IPFS/Arweave status).

Auth and data flow: authorization code + PKCE against Pyloros as a public client; access token in memory only with refresh-token rotation, nothing in localStorage. Uploads go to the API over tus; downloads use the streamed content endpoint. Live updates use a fetch-based SSE client (EventSource can't send an Authorization header). Built with adapter-static and served from the app domain under a strict CSP, never from the sites domain.

Testing: view models with Vitest and fake services; views with Testing Library; end to end with Playwright against the compose stack; `svelte-check` in CI; the API client is regenerated from OpenAPI in CI so a breaking API change fails the web build.

## Tamper-evident audit log

Each tenant's audit log is a hash chain with signed checkpoints, so editing or deleting any entry is detectable.

- **What is logged**: denied authz decisions, shares, links, file requests, downloads of shared content, deletions, key operations, hook and webhook changes, publishes, admin actions. Entries derive from the event stream.
- **Chain**: `entry_hash = SHA-256(prev_hash ‖ canonical_json(entry))`. A single elected writer (advisory lock) appends, so nodes can't fork the chain. The API's DB role can only INSERT; it has no UPDATE or DELETE grants.
- **Checkpoints**: hourly or daily, the head hash is signed with an Ed25519 key in KMS and optionally anchored to Arweave (hash only), giving external proof of ordering.
- **Verify**: `rustdrive admin audit verify [--from seq]` and `POST /v1/admin/audit/verify` recompute the chain and check signatures and anchors. CI includes a tamper test: edit one row and verify fails at that seq.
- **Export**: to a SIEM via webhooks or a JSONL stream.

## Risk register

Every mitigation is a commitment tied to a phase.

| Risk | Committed mitigation | Phase |
| --- | --- | --- |
| Termite: young project, not on crates.io | Git dependency pinned to a tag and commit; license (`MIT OR Apache-2.0`) recorded and re-checked on upgrades; views as pure functions of state; kept out of the server crates and `rustdrive-client` (`termite-free` CI job). The CLI uses it only for styled output and falls back to its plain text, the tested contract, whenever styling is off or a frame cannot be laid out (was: "CLI independent of Termite", until visual-refresh). Every build now carries the TUI (the `tui` feature is gone, tui-console K20); it reads no server configuration and opens only on a terminal, so a server node gains code but no attack surface | 4 |
| RustFS maturity | Only its S3 API, behind BlobStore; conformance suite in CI against RustFS and MinIO; pinned image versions | 0–1 |
| Pyloros still under development | Only documented OAuth and ReBAC endpoints (`openapi/rebac.yaml`); contract tests against a pinned Pyloros image in CI | 2 |
| ReBAC call volume and latency on listings | `check/bulk` per page, short-TTL decision cache, local `share_index`, co-located with Pyloros; perf budget test in CI | 2 |
| Accidental public or permanent publication | Encryption on by default; plaintext only via publish with `site.publish` + explicit confirmation; anchor-only Arweave mode | 1, 6 |
| GDPR erasure vs. Arweave/IPFS permanence | Crypto-shredding (destroy DEK or KEK); documented in the privacy policy | 1, 6 |
| Large files through API nodes | Backpressured streaming, segment-aligned Range, per-node throughput metrics, horizontal scaling; presigned URLs only for published plaintext | 1, 7 |
| Convergent encryption reveals "same file" within a tenant | Dedup scoped per tenant; HMAC'd object keys; confidential folders use random DEKs | 1 |
| WASM hook escape or resource abuse | Separate hook-worker process, fuel + epoch deadline + memory limiter, no WASI FS, egress allowlist, admin-only install, audited | 5 |
| Hostile picture exploits a decoder in the worker, which holds the keys | Pure-Rust decoders in a WebAssembly module with no imports, a fresh wasmtime instance per file with exact memory and time limits, the answer checked before it is stored; wasmtime on its long-term-support line with the advisory check failing CI; refusals recorded so a bad file is not decoded again; two decodes per shard; the off switch and the `ThumbnailRenderer` port to move decoding out of the process ([thumbnails](thumbnails.md)) | `thumbnails-previews` |
| A thumbnail outlives the content it shows, or shows it to someone who may not read it | Same access check as a download (404 audited, 410 after a shred); one function ends thumbnails in the transaction that shreds or collects the content, foreign keys without cascade, a locked re-check at the job's commit, race tests, every deletion path registered; none through a capped share link | `thumbnails-previews` |
| A file reaches a model gateway against somebody's will, or insights outlive it | Off by default; the organization's consent to one provider and notice, write access per file, never below a confidential folder; all checked again and audited in the transaction before each request; no name or identifier in a prompt; `drop_derived` ends insights with the content, race tests in every order, a marker test over logs, jobs, events and tables ([AI insights](ai.md)) | `ai-metadata-pipeline` |
| Webhook SSRF and data leakage | HTTPS only, private-IP blocking after DNS resolution, per-tenant allowlist, authz re-check at delivery, IDs not content | 5 |
| WebDAV Basic auth | TLS only, scoped and revocable app passwords with last-used tracking, rate limits, never the account password | 4 |
| Anonymous file-request abuse | Rate limits, size and count caps, virus scan + pre-commit hooks before the owner sees files, expiry | 2 |
| Audit chain contention or forks across nodes | Single elected writer, signed checkpoints, verify tooling + tamper test in CI | 1, 7 |
| Token theft from the browser (XSS) | Access token in memory only, refresh-token rotation, strict CSP, app served only from the app domain, user content only rendered on the sites domain or sandboxed | 1 |

## Resolved questions

| Question | Decision |
| --- | --- |
| Multi-tenant or single-org? | Multi-tenant from day one: a tenant is a Pyloros organization. A single-org install is one tenant |
| Who pays Arweave and pinning costs? | Tenant credits, mapped to Pyloros entitlements |
| S3 bucket mapping | One bucket per drive, plus optional bucket aliases for folders |
| Production KMS | Both behind `KmsPort`: Vault Transit by default for self-hosted, AWS KMS when deployed on AWS |
| Sites domain | A separate registrable domain from the app, so published sites never see app cookies. It is configuration, `sites.domain`, with no default: the `sites` role refuses to start without it, and refuses a domain that shares a registrable domain (public suffix list) with an app host. Docs and the production sample use the placeholder `rustdrive-sites.example`; development and CI use `sites.localhost`. Registering the real domain, with wildcard DNS and TLS, is a ROADMAP follow-up that blocks the first production deployment of the `sites` role, not phase 6 (phase 6, decision C16 and open question 1) |
| Who pays Arweave uploads in phase 6? | One installation wallet funded by the operator (`arweave.wallet_file`); uploads are charged to a local per-tenant credits ledger in winston that operators fill with `rustdrive admin credits grant`, until Pyloros entitlements replace the grant (phase 6, decisions C11 and C12) |
| Termite license | Resolved: Termite is `MIT OR Apache-2.0`; the TUI may ship in release builds |
