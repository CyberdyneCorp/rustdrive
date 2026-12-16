# Operating Rustdrive

How to run the `rustdrive` binary: commands, roles, configuration, health checks and shutdown.

## Commands

| Command | What it does |
| --- | --- |
| `rustdrive serve --role <roles>` | Runs the listed roles in this process. Add `--migrate-on-start` to apply pending migrations instead of refusing to start. |
| `rustdrive migrate` | Applies pending database migrations in order: the catalog's (`migrations-catalog/`, schema `rustdrive_catalog`, in `database.catalog.url` or else shard `s0`'s database), then every configured shard's, printing one line per database (`catalog: ...`, `shard s0: ...`). Running it again applies nothing. A failure on one database does not stop the others; the command then exits non-zero naming them. A shard that takes part in an online tenant move and has migrations pending is refused, naming the moves (phase 9); `rustdrive migrate --abort-online-moves` aborts those moves first, then migrates ([online moves](ops/sharding/online-moves.md#aborting-online-moves-before-an-upgrade)). Migrations are forward-only: there is no revert ([sharding runtime](ops/sharding/runtime.md#migrations)). |
| `rustdrive admin keys rotate --tenant <org> [--wait]` | Starts or resumes rotating a tenant's KEK (every DEK is re-wrapped by the worker role's resumable `keys.rotate` job); `--wait` follows the progress until it ends. See [keys.md](keys.md). |
| `rustdrive admin keys status --tenant <org>` | Prints the tenant's active KEK version, cipher and latest rotation. |
| `rustdrive admin keys abort --tenant <org>` | Marks the tenant's running rotation failed when its job keeps failing, so a new rotation can start. Audited. |
| `rustdrive admin keys shred --tenant <org> (--version-id <id> \| --all --confirm <org>)` | Crypto-shreds one blob's DEK, or every KEK of the tenant (a fresh KEK keeps new uploads working). Irreversible and audited. |
| `rustdrive admin audit verify --tenant <org> [--from <seq>]` | Re-computes a tenant's audit hash chain and checks its signed checkpoints; exits non-zero at the first failing entry. |
| `rustdrive admin quota plan\|override\|status\|sync --tenant <org> ...` | Records a tenant's plan (`operator` plan source), sets or clears its limit override, prints its plan cache and usage, or queues its plan sync. Plans and overrides are audited as `operator:cli`. See [quotas.md](quotas.md#operator-commands). |
| `rustdrive admin usage reconcile --tenant <org> [--dry-run]` | Recomputes a tenant's usage counters now and prints the drift per scope. |
| `rustdrive admin usage snapshots (--tenant <org> \| --all) --from <day> --to <day> [--csv]` | Lists daily usage snapshots, with physical bytes, from every configured shard. |
| `rustdrive openapi` | Prints the OpenAPI 3.1 document of the REST API (the committed `openapi/rustdrive.json`). |
| `rustdrive version` | Prints the version. |
| `rustdrive login`, `logout`, `whoami`, `ls`, `cp`, `mv`, `rm`, `share`, `link`, `request`, `meta`, `changes`, `sync`, `audit verify`, `usage` | The client commands (phase 4b): clients of the REST API that read no server configuration and take `--server`, `--org` and `--json`. Usage errors exit 2; the other exit codes are listed in `crates/cli/src/exit.rs`. `login`, `logout`, `whoami`, `ls`, `cp`, `mv`, `rm`, `meta` and `sync` work; the others answer "not implemented" (exit 1) until their phase-4b tasks land. Local state: tokens in the OS keychain or `~/.config/rustdrive/tokens.json` (0600), the server `login` signed in to in `~/.config/rustdrive/cli.json` (used when `--server` is absent), and the upload resume cache in `~/.cache/rustdrive/uploads.json` (XDG variables honoured). Server commands ignore the client options, and client commands ignore `--config` (`RUSTDRIVE_CONFIG`). |

The `admin` commands are part of the command line already; this build answers "not implemented" until their phase-1 tasks land.

`rustdrive admin shard list` and `rustdrive admin tenant list|show` read through the same application use cases as the operator API (`crates/application/src/operator/`), with the command line's 10 s shard timeout and no cache or rate limit; their output is unchanged. They run on the server's configuration and need no token. The API is described in [ops/operator-api.md](ops/operator-api.md).

`--config <file>` (or `RUSTDRIVE_CONFIG`) names a TOML config file for any command.

## Roles

One binary runs every role. Each node is stateless, so roles scale independently.

| Role | Status in this build | What it serves |
| --- | --- | --- |
| `api` | Available | REST API (`/v1`, `/openapi.json`), `/healthz`, `/readyz` |
| `worker` | Available | Background jobs and singleton tasks (see [Background jobs](#background-jobs)) |
| `s3` | Available, in progress (phase 4a) | S3-compatible API on `s3.listen`. Anonymous requests get `403 AccessDenied`. Until access keys land (`/v1/access-keys` answers `501`), every signed request gets `503 ServiceUnavailable`: no credential can be verified |
| `dav` | Available, in progress (phase 4a) | WebDAV under `/dav` on `dav.listen`, HTTP Basic with an app password (Class 1: browse, GET with `Range`, PUT as a new version, DELETE to the trash, MKCOL, COPY, MOVE, dead properties in `dav.props`; `Depth: infinity` refused). MOVE and COPY are checked whole before an existing destination is replaced (it goes to the trash as one entry), so a refused request changes nothing; COPY of a folder copies its subtree in one step and keeps its confidential flag (a `Depth: 0` COPY of a confidential folder is `403`). The request ID follows the API rule: a plain client `X-Request-Id` of up to 64 characters, else a generated one. A request must arrive through an `api.trusted_proxies` peer with `X-Forwarded-Proto: https`, else `403`, unless `dav.allow_insecure_http` is set. Until app passwords land, a request with Basic credentials gets `503`; LOCK is not offered until WebDAV locks land |
| `mcp` | Available | MCP at `/mcp` (streamable HTTP, stateless) and its protected-resource document, `/healthz`, `/readyz`, on `mcp.listen` (see [MCP](#mcp)) |
| `hooks` | Available, in progress (phase 5) | The WebAssembly sandbox for upload hooks on `hooks.listen`. It needs only `hooks.*` (no database, blob store, KMS or identity) and refuses to start without `hooks.token`. Until the runtime lands every request is refused. Without a reachable hooks role, an upload that a pre-commit hook is bound to is rejected unless the binding fails open; uploads without bindings are unaffected |
| `sites` | Available, in progress (phase 6) | Folders published as static websites at `<slug>.<sites.domain>` on `sites.listen`, with `/healthz` and `/readyz`. It needs `database.*`, `blob.*` and `kms.*` but no identity or authorization settings, and refuses to start without `sites.domain` or when it shares a registrable domain with an app host. It never sets cookies; serve it from a registrable domain other than the app's (see [Sites](#sites)) |

Every role also serves `/metrics`, `/healthz` and `/readyz` on `observability.metrics_addr` (see [Health and readiness](#health-and-readiness)).

An unknown role, an empty list, or a role from a later phase stops the process before it binds any port.

## Configuration

Sources, later ones overriding earlier ones:

1. Built-in defaults.
2. The TOML file from `--config`.
3. Environment variables named `RUSTDRIVE_<SECTION>__<KEY>`. Example: `RUSTDRIVE_API__LISTEN=127.0.0.1:9090` sets `api.listen`. Other `RUSTDRIVE_*` variables without `__`, such as `RUSTDRIVE_CONFIG`, are not settings and are ignored.

Unknown keys are rejected. Configuration errors name the setting, never its value.

### Secrets

`database.url`, `database.audit_url`, `blob.secret_access_key`, `api.signing_key`, `identity.introspection_client_secret`, `kms.vault_token`, `authz.pyloros.client_secret`, `hooks.token`, `ipfs.cluster_token`, `database.replica_url`, `observability.sentry_dsn`, `database.catalog.url` and each shard's `database.shards.<id>.url`, `database.shards.<id>.audit_url`, `database.shards.<id>.replica_url`, `database.shards.<id>.replication_url` and `database.shards.<id>.move_admin_url` hold secrets. They are accepted only:

- from the environment (`RUSTDRIVE_DATABASE__URL`, `RUSTDRIVE_BLOB__SECRET_ACCESS_KEY`, ...), or
- from a file named by the matching `*_file` setting, e.g. `database.url_file` (a trailing newline is removed).

A secret written into the TOML file stops the process with an error. Secrets are never accepted as command-line arguments, and they are redacted from logs and debug output.

### Settings

| Key | Default | Required by | Purpose |
| --- | --- | --- | --- |
| `api.listen` | `0.0.0.0:8080` | | Address the api role listens on |
| `api.probe_timeout_ms` | `2000` | | Upper bound for one readiness probe |
| `api.signing_key` | | | HMAC key for page tokens, change-feed cursors and S3 `ListObjectsV2` continuation tokens (secret), at least 32 bytes. Every api and s3 node must use the same key; without it each process signs with a random key (single-node development only) |
| `api.signing_key_file` | | | File holding `api.signing_key` |
| `api.idempotency_ttl_hours` | `24` | | How long a stored `Idempotency-Key` response is replayed |
| `api.cors_allowed_origins` | `[]` | | Origins (`scheme://host[:port]`, no path or wildcard) of a web app served from another origin. Empty sends no CORS headers. Bearer tokens only, so credentials are never allowed. Only real preflights (`OPTIONS` with `Origin` and `Access-Control-Request-Method`) are answered by the CORS layer; any other `OPTIONS`, such as the tus capabilities request `OPTIONS /v1/uploads`, reaches the API. Env form: `RUSTDRIVE_API__CORS_ALLOWED_ORIGINS='["http://127.0.0.1:28080"]'` |
| `api.trusted_proxies` | `[]` | | Reverse proxies (IP addresses or CIDR blocks) in front of the api, s3 and dav roles. The dav role accepts a request only from one of them with `X-Forwarded-Proto: https` (unless `dav.allow_insecure_http`). When a request arrives from one of them, the client address used by the per-IP limits of the public routes (`/v1/s`, `/v1/r`) and of failed S3 authentications is the right-most `X-Forwarded-For` entry that is not itself a trusted proxy; entries left of it are client-written and ignored. Empty ignores `X-Forwarded-For`, so behind a proxy every client would share the proxy's address. Env form: `RUSTDRIVE_API__TRUSTED_PROXIES='["10.0.0.0/8"]'` |
| `database.url` | | api, worker | PostgreSQL connection string (secret) |
| `database.url_file` | | | File holding `database.url` |
| `database.audit_url` | `database.url` | | Connection of the audit writer, the only database role allowed to append to `audit_log` (secret). Use a separate role in production |
| `database.audit_url_file` | | | File holding `database.audit_url` |
| `database.max_connections` | `24` | | Size of the work pool per process: requests, `jobs.concurrency` job slots, the `LISTEN` connection and the audit writer's tick. Singleton locks have their own pool (`database.lock_connections`); keep at least `jobs.concurrency` + 4 on worker nodes |
| `database.lock_connections` | `32` | | Size of the pool that holds singleton locks, on worker nodes. Each singleton a node leads keeps one of its connections for as long as it leads, so leading never takes a job slot's or a request's connection, and busy job slots never delay a takeover. Keep it at least the registered singletons + 4 (departed purge, replication janitor, audit writer, one spare): 19 registered singletons with phase 7 and a ReBAC backend, 21 once quotas add `quotas.plan_sync` and `usage.reconcile`, 22 once retention policies add `versions.prune`, plus the departed purge (`tenants.departed_purge`), the replication janitor (`moves.replication_janitor`, with more than one shard) and the audit writer (`audit.writer`), each holding one more on the node that leads it. A worker refuses to start when it is below that. From `2` to `1000` |
| `database.replica_url` | | | A streaming replica that serves folder listings and metadata reads (secret). Unset, every read goes to the primary. Writes, authorization checks and locks always use `database.url`. Must be a `postgres://` or `postgresql://` URL |
| `database.replica_url_file` | | | File holding `database.replica_url` |
| `database.replica_max_wait_ms` | `200` | | How long a read carrying an `X-Rustdrive-Consistency` token waits for the replica to replay the client's last write before it reads the primary instead. From `0` to `5000` |
| `database.catalog.url` | shard `s0`'s database | | The catalog database of a sharded installation: tenant placements, routing keys, the shard registry and tenant moves (secret; [sharding](ops/sharding/README.md)). Unset, the catalog schema `rustdrive_catalog` lives in shard `s0`'s database, as it does in the single-database form |
| `database.catalog.url_file` | | | File holding `database.catalog.url` |
| `database.catalog.max_connections` | `8` | | Size of the catalog pool per process |
| `database.shards.<id>.url` | | api, worker (shard form) | Shard `<id>`'s PostgreSQL connection string (secret). The shard form replaces `database.url`, `database.audit_url` and `database.replica_url`: setting both forms stops startup naming one setting of each. `<id>` is 1 to 16 characters of `a-z` and `0-9` starting with a letter, so `RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE` names shard `s1`. Until per-shard runtimes land (phase 8), a node serves the first shard by ID |
| `database.shards.<id>.url_file` | | | File holding `database.shards.<id>.url` |
| `database.shards.<id>.audit_url` | `database.shards.<id>.url` | | The shard's audit-writer connection (secret), as `database.audit_url` |
| `database.shards.<id>.audit_url_file` | | | File holding `database.shards.<id>.audit_url` |
| `database.shards.<id>.replica_url` | | | The shard's streaming replica (secret), as `database.replica_url` |
| `database.shards.<id>.replica_url_file` | | | File holding `database.shards.<id>.replica_url` |
| `database.shards.<id>.max_connections` | `24` | | The shard's work pool per process, as `database.max_connections`. From `2` to `10000` |
| `database.shards.<id>.lock_connections` | `32` | | The shard's singleton lock pool per worker, as `database.lock_connections`. From `2` to `1000` |
| `database.shards.<id>.replica_max_wait_ms` | `200` | | As `database.replica_max_wait_ms`, for the shard's replica. From `0` to `5000` |
| `database.shards.<id>.replication_url` | | worker (online moves from the shard) | How other shards' subscriptions reach this shard as the source of an online tenant move (secret): a `postgres://` URL for the `rustdrive_replication` role with `sslmode=verify-full`; another `sslmode` stops startup unless `move.online.allow_insecure_transport` is set. Mount it only on worker nodes that run the mover; it ends up in the destination's `pg_subscription` (readable by superusers only) for the move's duration and is never logged or stored in the catalog ([online moves](ops/sharding/online-moves.md)) |
| `database.shards.<id>.replication_url_file` | | | File holding `database.shards.<id>.replication_url` |
| `database.shards.<id>.move_admin_url` | `database.shards.<id>.url` | | The schema-owner connection the mover uses to create and drop the shard's publications and subscriptions (secret), a `postgres://` URL. Defaults to the shard's `url`, which `rustdrive migrate` uses; mount it only on worker nodes that run the mover |
| `database.shards.<id>.move_admin_url_file` | | | File holding `database.shards.<id>.move_admin_url` |
| `blob.endpoint` | | api, worker | S3 endpoint of RustFS (or another S3-compatible store). Must be `https://` unless `blob.allow_http` is set |
| `blob.region` | `us-east-1` | | S3 region |
| `blob.bucket` | `rustdrive` | | Bucket holding blobs |
| `blob.access_key_id` | | api, worker | S3 access key ID |
| `blob.secret_access_key` | | api, worker | S3 secret key (secret) |
| `blob.secret_access_key_file` | | | File holding `blob.secret_access_key` |
| `blob.force_path_style` | `true` | | Path-style addressing; RustFS and MinIO need it |
| `blob.allow_http` | `false` | | Allow a plain `http://` endpoint. Development only |
| `identity.issuer` | | api | Pyloros OpenID issuer URL |
| `identity.audience` | `rustdrive` | | Required `aud` of access tokens |
| `identity.roles_client_id` | | | Pyloros client whose roles are Rustdrive's: `<id>:admin` becomes `rustdrive:admin`; other clients' roles are ignored |
| `identity.jwks_cache_seconds` | `300` | | How long the JWKS is cached; a token with an unknown `kid` refreshes it at once |
| `identity.clock_skew_seconds` | `30` | | Tolerated clock difference when checking `exp` and `nbf` |
| `identity.introspection_client_id` | | | Client for token introspection, the fallback when a token cannot be verified locally |
| `identity.introspection_client_secret` | | | Its secret (secret) |
| `identity.introspection_client_secret_file` | | | File holding `identity.introspection_client_secret` |
| `identity.cli_client_id` | | | Public Pyloros client the `rustdrive` CLI and TUI sign in as (device flow), published as `rustdrive_cli_client_id` in the api role's protected-resource document |
| `identity.resource_url` | | | Public URL of the api role, such as `https://drive.example.com`: the `resource` of its protected-resource document at `/.well-known/oauth-protected-resource`, which `rustdrive login --server` reads. Without it (or `identity.issuer`) the document is not served and `login` needs `--issuer` and `--client-id`. A value that is not an http(s) URL stops startup |
| `kms.backend` | `local-file` | | `local-file` (development and tests only) or `vault-transit` |
| `kms.key_id` | `rustdrive-master` | | Master key that wraps tenant KEKs and secrets |
| `kms.signing_key_id` | `rustdrive-audit` | | Ed25519 key that signs audit checkpoints |
| `kms.local_key_file` | | | `local-file`: the master key file |
| `kms.vault_addr` | | | `vault-transit`: Vault address |
| `kms.vault_mount` | `transit` | | `vault-transit`: mount path of the transit engine |
| `kms.vault_token` | | | `vault-transit`: Vault token (secret) |
| `kms.vault_token_file` | | | File holding `kms.vault_token` |
| `drive.max_depth` | `14` | | Folder levels allowed below a drive root. Pyloros permission checks stop at 16 hops, so keep it at 14 or below |
| `drive.trash_retention_days` | `30` | | Days a trashed item is kept before the purge deletes it |
| `upload.simple_max_bytes` | `33554432` | | Largest simple upload (32 MiB); larger files use resumable uploads |
| `upload.max_bytes` | `1099511627776` | | Largest resumable upload (1 TiB), advertised as `Tus-Max-Size` |
| `upload.expiry_hours` | `24` | | Hours an unfinished resumable upload lives before it is removed |
| `changes.retention_days` | `30` | | Days a change-feed cursor stays valid (older ones get 410); the `changes.purge` singleton deletes events a day after that ([change feed](api/changes.md#retention)) |
| `changes.watch_keepalive_seconds` | `20` | | Seconds between keepalive comments on an idle `GET /v1/changes/watch` stream. From `1` to `300`; a value outside stops startup |
| `changes.watch_max_streams_per_principal` | `10` | | Change streams one principal may hold open on one api node; one more answers 429 `rate_limited`. From `1` to `1000` |
| `changes.watch_max_seconds` | `900` | | Longest a change stream stays open before the server ends it; the client reconnects with `Last-Event-ID`. From `10` to `86400` |
| `jobs.concurrency` | `4` | | Jobs one worker process runs at once |
| `jobs.lease_seconds` | `60` | | How long a claimed job is leased before another worker may take it |
| `jobs.poll_interval_ms` | `1000` | | Pause between polls of an empty queue |
| `jobs.max_attempts` | `5` | | Attempts before a job is dead-lettered, for kinds without their own limit |
| `jobs.kinds.<kind>.max_running` | set in code | | Cluster-wide cap on running jobs of one kind, e.g. `[jobs.kinds."trash.purge"]` in the TOML file. Naming a kind no handler is registered for fails startup |
| `jobs.kinds.<kind>.max_attempts` | `jobs.max_attempts` | | Attempts before a job of that kind is dead-lettered |
| `audit.checkpoint_every_entries` | `1000` | | Write a signed checkpoint after this many new entries of a tenant... |
| `audit.checkpoint_every_seconds` | `300` | | ...or after this many seconds, whichever comes first |
| `audit.retired_signing_key_ids` | `[]` | | Former `kms.signing_key_id` values whose checkpoints verification still accepts. A checkpoint signed by any other key fails verification |
| `authz.backend` | `postgres` | | Where access decisions come from: `postgres` (the phase-1 drive-membership tables, no sharing; development without Pyloros only, removed when phase 2 ships) or `pyloros` (the Pyloros ReBAC graph decides every node and drive; the membership tables only name candidate drives). With `pyloros`, `authz.pyloros.*` must name the service client; an unreachable graph answers 503, never a denial or an allow |
| `authz.cache_ttl_seconds` | `5` | | How long one node caches a ReBAC decision. Grants and revocations clear it at once on the node that made them and through the event bus on the others; errors are never cached. `0` disables the cache |
| `authz.pyloros.url` | | api, worker with `pyloros` | Base URL of the Pyloros ReBAC API |
| `authz.pyloros.client_id` | | api, worker with `pyloros` | Confidential Pyloros client whose client-credentials token calls the ReBAC API |
| `authz.pyloros.client_secret` | | api, worker with `pyloros` | Its secret (secret) |
| `authz.pyloros.client_secret_file` | | | File holding `authz.pyloros.client_secret` |
| `authz.pyloros.request_timeout_ms` | `1000` | | Upper bound for one check or lookup; past it the request answers 503 `unavailable`, never a denial |
| `authz.pyloros.write_timeout_ms` | `2000` | | Upper bound for delivering a relationship batch on the request path; past it the change is compensated and the request answers 503 |
| `links.public_base_url` | | | Origin of the web app serving `/s/{token}`, used to build share-link URLs (`<origin>/s/<token>`). Without it the URLs are relative (`/s/<token>`) |
| `links.max_expiry_days` | `0` | | Longest lifetime a share link may be given, and the lifetime of links created without an expiry; `0` allows links that never expire. At most `36500`; a larger value stops startup |
| `links.password_attempts_per_minute` | `10` | | Wrong passwords allowed per link and client (an IPv4 address or an IPv6 /64) per minute (at least 1); then 429 `rate_limited` with `Retry-After`, even for the right password, until the minute passes. See [Rate limits](#rate-limits) |
| `links.link_password_attempts_per_minute` | `100` | | Wrong passwords allowed per link from every client together per minute (at least 1), against guessing from many addresses; then 429 for everyone until the minute passes |
| `links.failed_opens_per_minute` | `30` | | Opens of unknown or gone tokens allowed per client (an IPv4 address or an IPv6 /64) per minute (at least 1); then every open from that client answers 429 until the minute passes. See [Rate limits](#rate-limits) |
| `links.max_concurrent_password_checks` | `8` | | Argon2id runs (share-link password checks and hashes, about 19 MiB and one blocking thread each) allowed at once in the process (at least 1); past it a request answers 503 `unavailable` with `Retry-After: 1` rather than queueing |
| `file_requests.public_base_url` | | | Origin of the web app serving `/r/{token}`, used to build file-request URLs. Without it the URL a new request returns is relative (`/r/{token}`) |
| `file_requests.max_file_bytes` | `1073741824` | | Largest file one file-request upload may carry (1 GiB), whatever the request allows |
| `file_requests.uploads_per_minute` | `10` | | Uploads allowed per client address per minute, across file requests; then 429 `rate_limited` with `Retry-After` |
| `file_requests.request_uploads_per_minute` | `60` | | Uploads allowed into one file request per minute, from every client together; then 429 `rate_limited` with `Retry-After` |
| `metadata.max_doc_bytes` | `65536` | | Largest metadata document per namespace, in serialized JSON bytes; a larger write is 413 `payload_too_large`. From `1` to `65536`; a value outside stops startup |
| `search.batch_size` | `200` | | Search candidates read per batch; each batch is confirmed by one authorization round before results are returned. From `1` to `1000`; a value outside stops startup |
| `search.max_batches` | `5` | | Batches one search request examines before it returns a partial page with a `nextPageToken`. From `1` to `20`; a value outside stops startup |
| `search.max_share_roots` | `10000` | | Most nodes shared with the caller (directly, through groups or the organization) that a search scope includes, as for Shared with me. From `1` to `10000`; a value outside stops startup |
| `virus_scan.backend` | `clamav` | | What scans file-request uploads before they leave quarantine: `clamav` (clamd) or `fake` (flags the EICAR test string only and releases everything else; refused at startup unless `virus_scan.allow_fake` is set) |
| `virus_scan.clamd_addr` | `127.0.0.1:3310` | | `clamav`: `host:port` of clamd |
| `virus_scan.timeout_seconds` | `360` | | Deadline for each step of a scan: connecting, sending each chunk, and clamd's verdict after the last byte; a timeout retries the `virus_scan` job. Must exceed clamd's `MaxScanTime` (compose: 300 s). See [Virus scanning](#virus-scanning) |
| `virus_scan.max_stream_bytes` | `1073741824` | | `clamav`: largest content sent to clamd (1 GiB); a larger file stays quarantined. Keep it at most clamd's `StreamMaxLength`; startup fails when it is below `file_requests.max_file_bytes`. See [Virus scanning](#virus-scanning) |
| `virus_scan.allow_fake` | `false` | | Accepts `virus_scan.backend = "fake"`. Development and tests only: in production it would release malware from quarantine. The worker logs a warning at startup while it is in use |
| `virus_scan.quarantine_max_age_hours` | `72` | | Age at which the `virus_scan.sweep` singleton deletes an upload that is still quarantined (its scan job dead-lettered and not requeued); at least 1 |
| `observability.metrics_addr` | `127.0.0.1:9464` | | Address of the observability listener, served by every role: Prometheus `/metrics`, `/healthz` and `/readyz` |
| `observability.otlp_endpoint` | | | OpenTelemetry collector that receives traces over OTLP/HTTP with protobuf (`http://otel-collector:4318`; gRPC is not supported). Unset, no traces are exported. Must be an `http://` or `https://` URL |
| `observability.trace_sample_ratio` | `0.1` | | Share of new traces that are sampled, from `0` to `1`. A request that arrives with a sampled `traceparent` from a trusted proxy keeps the caller's decision, so a trusted proxy must drop or overwrite a client's `traceparent` ([observability](ops/observability.md#how-a-trace-crosses-roles)) |
| `observability.service_namespace` | `rustdrive` | | `service.namespace` of exported traces; `service.name` is the role. Must not be blank |
| `observability.sentry_dsn` | | | Sentry (or Sentry-compatible) DSN that receives errors and panics (secret). Unset, nothing is sent. Reports carry the trace ID and no personal data, request bodies or credentials |
| `observability.sentry_dsn_file` | | | File holding `observability.sentry_dsn` |
| `shutdown.readiness_grace_seconds` | `5` | | After a stop signal, keep serving with `/readyz` at 503 for this long |
| `shutdown.drain_seconds` | `30` | | Then wait at most this long for in-flight requests |
| `log.format` | `json` | | `json` (one object per line) or `pretty` |
| `log.level` | `info` | | `tracing` filter, e.g. `info` or `rustdrive=debug,info`. `RUST_LOG` overrides it. rmcp's `debug` and `trace` events are always dropped, whatever the filter says (see [MCP](#mcp)) |
| `s3.listen` | `0.0.0.0:8081` | | Address the s3 role listens on |
| `s3.region` | `us-east-1` | | Region S3 clients must sign for (others get `400 AuthorizationHeaderMalformed`); GetBucketLocation returns it. A name outside `[a-z0-9-]+` stops startup |
| `s3.multipart_expiry_hours` | `168` | | Age at which the `s3.multipart_expiry` singleton aborts an incomplete multipart upload and deletes its staged parts. From `1` to `720`; a value outside stops startup |
| `dav.listen` | `0.0.0.0:8082` | | Address the dav role listens on |
| `dav.allow_insecure_http` | `false` | | Accept WebDAV (Basic authentication) over plain HTTP. Development only: the dav role logs a warning at startup while it is set. Otherwise a request must arrive over HTTPS through a trusted proxy (`X-Forwarded-Proto: https`), else `403` |
| `dav.max_lock_seconds` | `3600` | | Longest WebDAV lock a client may take or refresh to. From `1` to `86400`; a value outside stops startup |
| `dav.safe_save_window_seconds` | `30` | | How far back a WebDAV DELETE of a file looks for a safe save to merge (an app renamed the original away, moved a new file into its name and now deletes the renamed original, all as the same user): within this window the new file's content becomes a new version of the original, which takes its name back and keeps its ID, history, shares and links ([WebDAV](webdav.md#safe-saves)). `0` turns the merge off. From `0` to `600`; a value outside stops startup |
| `access_keys.cache_seconds` | `30` | | How long a node keeps a verified access key or app password. A revocation evicts it on every node at once; the cache only bounds how long a missed eviction lasts. From `0` to `300` |
| `access_keys.failed_auth_per_window` | `10` | | Failed S3 or WebDAV authentications allowed per key ID and per client address in one window (at least 1); then `429` (S3 `SlowDown`) until the window passes |
| `access_keys.failed_auth_window_seconds` | `300` | | The window of `access_keys.failed_auth_per_window`. From `1` to `86400` |
| `mcp.listen` | `0.0.0.0:8083` | | Address the mcp role listens on |
| `mcp.audience` | `rustdrive-mcp` | | Required `aud` of `/mcp` access tokens: the audience of the `/mcp` resource in Pyloros. Tokens for `identity.audience` are refused with 401. The mcp role refuses to start when it is empty or equal to `identity.audience` |
| `mcp.resource_url` | | mcp | Public URL of `/mcp`, such as `https://drive.example.com/mcp`: the `resource` of the role's protected-resource document, whose URL every 401 names. Its path must be `/mcp`, the path the role serves; another path stops startup |
| `mcp.read_chunk_bytes` | `262144` | | Most bytes `read_file` returns per call (cut back to a UTF-8 boundary). From `1` to `4194304`; a value outside stops startup |
| `mcp.read_max_file_bytes` | `10485760` | | Largest file `read_file` reads without an explicit range; at least `mcp.read_chunk_bytes` |
| `webhooks.dispatch_interval_ms` | `1000` | | Pause between runs of the `webhooks.dispatch` singleton, which turns new events into webhook deliveries. From `10` to `60000` |
| `webhooks.failure_window_hours` | `24` | | A subscription whose deliveries all failed for this long is disabled (`disabledReason: delivery_failures`). From `1` to `720` |
| `egress.timeout_seconds` | `10` | | Total deadline of one outbound request (webhook delivery or hook `http-fetch`): DNS, connect, send and read. Also bounds the target check when a webhook is created. From `1` to `120` |
| `egress.max_response_bytes` | `1048576` | | Largest response body an outbound request reads; a longer one fails. From `1` to `67108864` |
| `egress.allow_private_targets` | `false` | | Lets outbound requests reach private, loopback and link-local addresses. Development only: it opens an SSRF path; the roles log a warning at startup while it is set |
| `egress.allow_http` | `false` | | Lets outbound requests use plain `http`. Development only, warned at startup like `egress.allow_private_targets` |
| `ipfs.mode` | `off` | | `off`: the pin routes and the IPFS site target answer 503 `unavailable`. `sidecar`: one Kubo per worker at `ipfs.rpc_url`; readiness fails while another worker is seen, since only IPFS Cluster replicates the pin set. `cluster`: adds and pins through IPFS Cluster at `ipfs.cluster_url`, IPNS through `ipfs.rpc_url` |
| `ipfs.rpc_url` | | worker with `ipfs.mode` `sidecar` or `cluster` | The Kubo RPC (`http://kubo:5001`). Admin-level: keep it on a private network. Reached outside the egress guard, without proxies or redirects |
| `ipfs.cluster_url` | | worker with `ipfs.mode` `cluster` | The IPFS Cluster REST API (`http://ipfs-cluster:9094`), on a private network |
| `ipfs.cluster_token` | | | Credential of the Cluster REST API (secret) |
| `ipfs.cluster_token_file` | | | File holding `ipfs.cluster_token` |
| `ipfs.timeout_seconds` | `300` | | Deadline of one Kubo or Cluster call; adds stream whole blobs. From `1` to `3600` |
| `ipfs.ipns_lifetime_hours` | `48` | | Lifetime of the IPNS records of IPFS sites; the `sites.ipns_republish` singleton republishes them every 12 hours. From `1` to `720` |
| `arweave.mode` | `off` | | `off`: archives, checkpoint anchoring and the Arweave site target answer 503 `unavailable`. `direct`: items in one ANS-104 bundle posted as a layer-1 transaction to `arweave.gateway_url` (arlocal in development and CI). `bundler`: one streamed data item per upload to `arweave.bundler_url` (Turbo-compatible; production) |
| `arweave.gateway_url` | | api and worker with `arweave.mode` not `off` | Arweave gateway for prices, statuses, item fetches and GraphQL (`https://arweave.net`). Reached through the egress guard; its host and the bundler's are the only allowed targets |
| `arweave.bundler_url` | | worker with `arweave.mode` `bundler` | Bundler that accepts signed data items (`https://upload.ardrive.io`) |
| `arweave.wallet_file` | | worker with `arweave.mode` not `off` | The installation's Arweave wallet (a JWK). Read only by the worker role, never logged; tenants never see or supply a key. Fund it as the operator; tenants pay through credits |
| `arweave.wallet_address` | | api with `arweave.mode` not `off` | The wallet's address: API nodes find checkpoint anchors by this owner. The worker checks it against `arweave.wallet_file` at startup |
| `arweave.confirmations` | `10` | | Confirmations after which an upload counts as confirmed and its credits are settled. From `1` to `1000` |
| `arweave.confirm_window_hours` | `48` | | An upload not confirmed this long after submission fails and its credits are refunded. From `1` to `720` |
| `arweave.poll_interval_seconds` | `60` | | Pause between two confirmation checks of one submission. From `1` to `3600` |
| `arweave.price_margin_percent` | `10` | | Added to the gateway's price for the estimate charged to tenant credits. From `0` to `1000` |
| `arweave.max_item_bytes` | `1073741824` | | Largest archive (1 GiB); a larger file is 413 at the estimate. From `1` to 10 GiB |
| `sites.listen` | `0.0.0.0:8090` | | Address the sites role listens on |
| `sites.domain` | | sites | Sites are served at `<slug>.<sites.domain>`. No default: the sites role refuses to start without it. Must be a lower-case DNS name of another registrable domain than every app host (cookies are shared within a registrable domain). The placeholder `rustdrive-sites.example` is used in these docs; development and CI use `sites.localhost`. Production needs a registered domain with wildcard DNS and a wildcard certificate |
| `sites.cache_seconds` | `30` | | How long a sites node caches slug, site and snapshot lookups; an unpublished site stops serving within this delay. From `0` to `60` |
| `sites.max_files` | `10000` | | Most files of one IPFS or Arweave snapshot; a larger publish is 413. From `1` to `1000000` |
| `sites.max_total_bytes` | `1073741824` | | Most bytes of one IPFS or Arweave snapshot (1 GiB); a larger publish is 413. From `1` to 100 GiB |
| `sites.default_csp` | `default-src 'self'` | | `Content-Security-Policy` of sites that set none; must not be blank |
| `sites.reserved_slugs` | `[]` | | Slugs refused on top of the built-in `www`, `api`, `app`, `admin`, `mail` and `static` |
| `publishing.confirmation_ttl_seconds` | `600` | | How long the confirmation token of an Arweave estimate or a publish preview stays valid; it is single-use. From `60` to `3600` |
| `hooks.listen` | `127.0.0.1:7070` | | Address the hooks role listens on. Keep it on a private network: `hooks.token` is its only guard |
| `hooks.endpoint` | | | `host:port` where the other roles reach the hooks role. Unset, no hook runs: registering a component answers 503 and an upload a pre-commit hook is bound to is rejected unless the binding fails open |
| `hooks.token` | | hooks; any role with `hooks.endpoint` | Shared secret callers present to the hooks role (secret), at least 32 bytes; a blank value counts as unset. The hooks role refuses to start without it |
| `hooks.token_file` | | | File holding `hooks.token` |
| `hooks.fuel_per_run` | `5000000000` | | WebAssembly fuel one run may burn before it ends as `limit_exceeded` |
| `hooks.memory_bytes` | `67108864` | | Linear memory one run may grow to (64 MiB), counted over all its memories together. From 1 MiB to 4 GiB |
| `hooks.pre_commit_budget_ms` | `2000` | | Wall-clock budget of one pre-commit run, which the upload waits for; past it the run ends as `timeout`. From `1` to `60000` |
| `hooks.post_commit_budget_ms` | `30000` | | Wall-clock budget of one post-commit run. From `1` to `600000` |
| `hooks.max_read_bytes` | `16777216` | | Most bytes of the file one run may read (16 MiB) |
| `hooks.max_component_bytes` | `16777216` | | Largest component a tenant may register (16 MiB); a larger one is 413. From `1` to 256 MiB |
| `hooks.compiled_cache_entries` | `64` | | Compiled components the hooks role keeps in memory |
| `hooks.run_retention_days` | `30` | | Days a hook run record is kept before the `hooks.run_retention` singleton deletes it. From `1` to `3650` |
| `gc.mode` | `dry_run` | | What the `blob.gc` and `blob.reconcile` singletons do with unreferenced blobs and orphan objects: `off` (nothing), `dry_run` (report what would be reclaimed, delete nothing) or `enforce` (delete once the grace period has passed) |
| `gc.grace_hours` | `168` | | How long a blob stays unreferenced, or an object without a blob row, before it may be deleted. From `1` to `8760`; `gc.mode = "enforce"` needs at least `24` |
| `gc.batch` | `500` | | Blobs claimed per sweep transaction. From `1` to `10000` |
| `worker.shards` | `[]` | | The shards whose jobs and singletons this worker runs; empty runs every configured shard. Each must be a configured shard. Env form: `RUSTDRIVE_WORKER__SHARDS='["s1"]'` |
| `tenancy.placement` | `least_tenants` | | How a new organization's tenant is placed: `least_tenants` picks, among active shards that accept tenants, the one with the fewest tenants per unit of weight (ties by ID). `rustdrive admin tenant place` pre-places an organization |
| `move.max_fenced_seconds` | `300` | | The longest a tenant move may keep the tenant's writes fenced; a move estimated longer needs `--force`. From `1` to `86400` |
| `move.drain_timeout_seconds` | `120` | | How long a move waits for the tenant's running jobs and queues to drain before it aborts. From `1` to `3600` |
| `move.source_retention_hours` | `24` | | How long a moved tenant's rows stay inert on the source shard before `tenants.departed_purge` deletes them. From `0` to `2160` |
| `move.copy_batch_rows` | `10000` | | Rows per transaction when a move copies or purges. From `1` to `1000000` |
| `move.online.fence_max_lag_bytes` | `16777216` | | An online move fences the tenant only while the destination trails the source by at most this much WAL (16 MiB). From `1` to 1 GiB |
| `move.online.fence_max_lag_ms` | `500` | | An online move fences the tenant only while the replication lag is at most this long. From `1` to `60000` |
| `move.online.fence_stable_samples` | `3` | | Consecutive samples, 1 s apart, within both lag limits before the fence. From `1` to `60` |
| `move.online.fence_lock_timeout_ms` | `500` | | How long one of the 3 attempts to take the fence lock waits for the tenant's running transactions; a timeout retries without fencing. From `10` to `10000`, and 3 attempts must fit `move.online.max_fence_seconds` |
| `move.online.max_fence_seconds` | `5` | | The longest an online move keeps the tenant's writes fenced: a move that would cross it unfences the tenant and catches up again. From `1` to `300` |
| `move.online.max_fence_attempts` | `3` | | Fences an online move may try before it aborts. From `1` to `20` |
| `move.online.verify_chunk_rows` | `10000` | | Rows per chunk of the verification pass before the fence. From `100` to `1000000` |
| `move.online.max_sync_hours` | `24` | | How long an online move may copy and catch up before it aborts. From `1` to `720` |
| `move.online.max_retained_wal_fraction` | `0.5` | | The share of the source's `max_slot_wal_keep_size` an online move's replication slots may retain before the move aborts, so a stalled destination never fills the source's disk. Greater than `0`, at most `1` |
| `move.online.post_verify_timeout_seconds` | `3600` | | How long the full verification after cut-over may hold its snapshot on the destination; past it the check is recorded as incomplete. From `60` to `86400` |
| `move.online.max_per_source_shard` | `1` | | Online moves running out of one shard at a time (each decodes the shard's whole WAL); others wait. From `1` to `16` |
| `move.online.max_per_destination_shard` | `1` | | Online moves running into one shard at a time. From `1` to `16` |
| `move.online.allow_insecure_transport` | `false` | | Accepts a `replication_url` without `sslmode=verify-full`, with a warning at startup. For kind and CI only; never in production |
| `operator.enabled` | `false` | | Serves the read-only operator API `/v1/operator/*` on the api role ([operator API](ops/operator-api.md)). Off, its routes answer 404 and nobody holds `drive.operator.read` |
| `operator.org_id` | | `operator.enabled` | The operator organization: the one organization in which `drive.operator.read` counts. A tenant admin who grants it in another organization gets 403 |
| `operator.cache_seconds` | `5` | | How long each api node reuses an operator answer for the same query; concurrent identical queries share one computation. `0` turns the cache off; at most `60` |
| `operator.rate_per_minute` | `120` | | Operator requests per subject per minute, counted in the catalog database for every api node (429 past it). From `1` to `10000` |
| `quotas.plan_source` | `operator` | | Where a tenant's plan comes from ([quotas](quotas.md)): `operator` (recorded with `rustdrive admin quota plan`) or `pyloros` (the organization's current `rustdrive` entitlement, once Pyloros lets a service client read entitlements). `pyloros` needs `authz.pyloros.url`, `client_id` and `client_secret`; a worker refuses to start without them |
| `quotas.product_key` | `rustdrive` | | The Pyloros product whose entitlements name plans |
| `quotas.plans.<plan>.storage_bytes` | | | The plan's storage limit in bytes (stored plus reserved logical bytes). No plan configured: usage is metered and nothing is limited. Plan names follow `^[a-z0-9][a-z0-9_.-]{0,63}$`; at most `9223372036854775807`. Env form: `RUSTDRIVE_QUOTAS__PLANS__PRO__STORAGE_BYTES=1099511627776` |
| `quotas.fallback_plan` | `free` | | The plan of a tenant without a current entitlement, and of every new tenant until its first plan sync. Must be one of `quotas.plans` when any is configured |
| `quotas.warning_levels` | `[80, 95]` | | Usage percentages that write `quota.warning`; `100` writes `quota.exceeded`. Strictly ascending, each from `1` to `99`. Env form: `RUSTDRIVE_QUOTAS__WARNING_LEVELS='[80, 95]'` |
| `quotas.hysteresis_percent` | `2` | | Percentage points usage must fall below a level before it drops (and `quota.cleared` is written below the lowest), so usage hovering at a threshold writes one event. At most `20`, below the lowest warning level |
| `quotas.sync_interval_seconds` | `900` | | How often the `quotas.plan_sync` singleton refreshes every resident tenant's plan. From `60` to `86400` |
| `quotas.sync_concurrency` | `4` | | Plan lookups the sync runs at a time. From `1` to `64` |
| `quotas.sync_timeout_ms` | `5000` | | Timeout of one plan lookup; a failed lookup keeps the cached plan. From `100` to `60000` |
| `quotas.sync_stale_alert_seconds` | `3600` | | Age of the oldest plan sync past which the sync logs a warning each pass. The `RustdriveQuotaPlanSyncStale` alert uses the default; change its threshold in `deploy/alerts/rules.yaml` with this. From `60` to `604800` |
| `usage.reconcile_interval_seconds` | `21600` | | How often the `usage.reconcile` singleton recomputes every tenant's counters from its versions and uploads. From `300` to `604800` |
| `usage.reconcile_timeout_seconds` | `300` | | Statement timeout of one tenant's reconcile. From `10` to `3600` |
| `usage.snapshot_retention_days` | `400` | | How long daily usage snapshots are kept. From `1` to `3650` |
| `retention.shorten_delay_hours` | `72` | | How long a confirmed change of a retention policy that can delete content sooner waits before it applies; until then the old values apply and the change can be cancelled. A change that only keeps content longer applies at once. From `1` to `720` |
| `retention.max_clock_skew_seconds` | `300` | | The largest difference between the database's clock and the worker's with which the trash purge, version pruning and blob GC still delete. From `1` to `3600` |
| `retention.paused` | `false` | | `true` stops all automatic permanent deletion: the trash purge, version pruning and blob GC delete nothing. Set it before the first start of a restored database |
| `retention.prune_interval_seconds` | `3600` | | How often the `versions.prune` singleton looks for versions past their policy. From `60` to `86400` |

The `retention.*` settings are checked at startup but have no effect yet: the jobs that read them come with the retention policies. Until then `retention.paused` does not stop the trash purge or blob GC (`gc.mode` does for GC).

## Health and readiness

Both endpoints are unauthenticated. Every role serves them on the observability listener (`observability.metrics_addr`, next to `/metrics`), checking the dependencies of every role the process runs, each once; orchestrators should probe there (the Helm chart does). The api, mcp and sites roles also serve them on their own listener, checking that role's dependencies only. The observability listener starts once every role listens.

| Endpoint | Answers |
| --- | --- |
| `GET /healthz` | `200 {"status":"alive"}` while the process runs |
| `GET /readyz` | `200` when every gating dependency is ready; `503` with `"failing": [...]` naming each failing one; `503 {"status":"draining"}` from the stop signal until the process exits (see [Shutdown](#shutdown)). A failing dependency that does not gate (`hooks`) is listed in `"degraded": [...]` with the status unchanged |

Dependencies checked, by role (each probe is bounded by `api.probe_timeout_ms`):

| Role | Dependencies |
| --- | --- |
| `api`, `mcp` | `database`, `blob_store`, `identity_provider`, `kms`, `hooks` |
| `s3`, `dav` | `database`, `blob_store`, `identity_provider` (only with `identity.issuer` set; access keys and app passwords need no issuer), `kms`, `hooks` |
| `worker` | `database`, `blob_store`, `kms`, `hooks`, `ipfs` |
| `sites` | `database`, `blob_store`, `kms` |
| `hooks` | none: a running process is ready |

- `database`: reachable and schema current.
- `catalog`: only with `database.catalog.url` set (every role but `hooks`); the catalog database is reachable and its schema current. The rate limits of anonymous actions and the IPFS worker heartbeats live there. Without it the catalog schema lives in the database, which `database` checks.
- `blob_store`: bucket reachable with the configured credentials.
- `identity_provider`: the Pyloros discovery document names the configured issuer.
- `kms`: the KMS returns random bytes (Vault: `transit/random`, which the documented policy allows); an unusable KMS configuration fails it. Every upload and download decrypts or encrypts through it, so it gates every role that serves or processes content.
- `hooks`: only with `hooks.endpoint` set; the hooks role accepts a TCP connection there. It is reported but does not gate readiness: without the hooks role only uploads bound to a fail-closed pre-commit hook are refused, and gating on it would take every caller out of rotation at once.
- `ipfs`: only with `ipfs.mode` other than `off`, on workers; fails exactly while the worker holds its IPFS work back (below): until its first heartbeat clears it and, in `sidecar` mode, while another worker node has heartbeated within 60 s (the log names IPFS Cluster).

Every check also sets the gauge `rustdrive_ready{dependency}` (1 ready, 0 not; a `shard:<id>` dependency also carries `shard`) on `/metrics`; the observability listener re-runs its checks every 15 s, so the gauge stays current where nothing polls `/readyz`.

With `ipfs.mode` other than `off`, every worker records a heartbeat every 15 s in the catalog (`rustdrive_catalog.ipfs_worker_heartbeats`, so workers of every shard count together) keyed by its node ID (the `HOSTNAME` environment variable, else its worker ID, so worker processes sharing one host and its Kubo count once). In `sidecar` mode a worker runs no IPFS work (the `ipfs.pin`, `ipfs.unpin`, `site.build` and `site.unpublish` jobs, the `ipfs.orphan_sweep` and `sites.ipns_republish` singletons) until its first beat finds it the only worker, and holds that work back, logging the same error, whenever another worker is seen; its other jobs keep running. The row stays while the worker drains and is removed after a clean stop. Sidecar mode means one worker: deploy it with a stop-before-start strategy (Kubernetes `Recreate`, not a surge rollout; the Helm chart renders `Recreate` for the worker in this mode) and a stable `HOSTNAME` (systemd units must set it), since a restart under a new node ID counts as a second worker until the old row is 60 s old. Responses never include versions, hostnames or error details; those go to the logs.

## Metrics

Every role serves Prometheus metrics at `GET /metrics` on `observability.metrics_addr`, a listener separate from the API port. It binds to loopback by default; expose it only to your monitoring network. Metric names start with `rustdrive_`; [`deploy/observability/metrics.yaml`](../deploy/observability/metrics.yaml) lists every one with its type, labels and roles (the contract, [ops guide](ops/README.md#metrics-contract)). In short:

- **Requests** (`api`, `s3`, `dav`, `mcp`): `rustdrive_http_requests_total{role,route,method,status_class}` and the histogram `rustdrive_http_request_duration_seconds{role,route,method}` (time to the response head). `route` is the matched path template (`/v1/files/{id}`), `fallback` when none matched (every S3 request); `method` is an HTTP or WebDAV method, else `other`.
- **Throughput**: `rustdrive_upload_bytes_total{interface}` and `rustdrive_download_bytes_total{interface}` count plaintext bytes through the encrypting and decrypting streams on this node, by `interface`: `api` (REST), `share` (share links and file requests), `s3`, `dav`, `mcp` and `sites` (downloads only). A server-side copy moves no client bytes and counts nothing.
- **Authorization**: `rustdrive_authz_check_duration_seconds{backend}` times the checks that reach the backend (`postgres`, or `pyloros` on decision-cache misses); `rustdrive_authz_cache_requests_total{result}` counts cache `hit`s and `miss`es (0 without the cache).
- **Change feed and webhooks**: `rustdrive_sse_streams` (open `/v1/changes/watch` streams on this node); on workers `rustdrive_webhook_deliveries_total{outcome}` (`succeeded`, `failed`, `blocked`, `skipped`, `abandoned`) and `rustdrive_webhook_auto_disabled_total`.
- **Jobs** (workers): `rustdrive_jobs_ready{kind}`, `rustdrive_jobs_oldest_ready_seconds{kind}`, `rustdrive_jobs_running{kind}` and `rustdrive_jobs_dead{kind}` describe the whole cluster's queue of each shard (label `shard`, `s0` with one database): each worker refreshes them with one grouped query when scraped, at most every 15 s, so every worker reports the same values (take the maximum). A job is ready when it is queued and due, or when it is running under an expired lease (its worker died and any worker may claim it again); its readiness age then counts from the end of that lease. `rustdrive_jobs_finished_total{kind,outcome,shard}` counts the attempts this node finished (`succeeded`, `retrying`, `dead`, `lease_lost`).
- **Leadership** (workers): `rustdrive_singleton_held{task,shard}` is 1 on the node holding the singleton lock of `task` on `shard` (every registered singleton, the audit chain writer `audit.writer` and the departed purge; the catalog's `tenants.mover` has no `shard`) and 0 on the others; summed over the workers it is 1 per task and shard. It follows the lock itself: 1 from the moment a node takes the lock (before its first tick ends), 0 as soon as the node releases it or a check inside a long tick finds it lost. The audit writer keeps its lock between ticks like every other singleton, so a standby takes over within the singleton takeover time.
- **Database pools**: `rustdrive_db_pool_connections{pool,state,shard}` for the `primary` pool and, on workers, the singleton `lock` pool, `idle` or `in_use`, read when scraped; `shard` names the pool's shard (`s0` in the single-database form).

Roles that run upload hooks (any role with `hooks.endpoint`) add `rustdrive_hook_runs_total{trigger,outcome}`, `rustdrive_hook_run_duration_seconds{trigger}` (a summary with quantiles, so p95 is read directly), `rustdrive_hook_fuel_consumed_total{trigger}` and `rustdrive_hook_unavailable_total{trigger}` (runs that could not start because no hooks role answered).

## API contract

The api role serves the REST API under `/v1` and its OpenAPI 3.1 document at `GET /openapi.json` (also printed by `rustdrive openapi`). Every error is `application/problem+json` with a stable `code` (for example `not_found`, `name_conflict`, `insufficient_scope`). An endpoint published in the contract before its implementation lands answers `501` with code `not_implemented`; every phase-1 and phase-2 endpoint is implemented.

## Startup and the database schema

`serve` refuses to start when the database schema or the catalog schema is behind the binary and tells you to run `rustdrive migrate`. If the database or the catalog is unreachable at startup, the process starts anyway; `/readyz` reports `database` (and `catalog`, when `database.catalog.url` names its own database) as failing until it is reachable and current. With several shards, `serve` refuses only when every shard is behind; `/readyz` gates on `catalog` and `shards` (any usable shard) and lists each shard as `shard:<id>`, degraded but not gating, while that shard's tenants get 503 `shard_unavailable` ([sharding runtime](ops/sharding/runtime.md#readiness)).

Both `rustdrive migrate` and `--migrate-on-start` connect with `database.url` (and with `database.catalog.url` for the catalog's migrations, when it is set), and the role that runs the migrations owns the tables. In production `database.url` is the `rustdrive_api` login, which must not own the tables: an owner is not bound by grants and can disable the audit triggers ([audit.md](audit.md#database-roles)). Run `rustdrive migrate` with `RUSTDRIVE_DATABASE__URL` set to a separate schema-owner credential (and, when `database.catalog.url` is set, `RUSTDRIVE_DATABASE__CATALOG__URL` too, or the catalog's tables are owned by the API role), and do not use `--migrate-on-start` there.

Migrations 1100–1104 re-key the event log, the audit log's event key and the audit queue by tenant (phase-8 tenant sharding). 1100 and 1101 build two indexes on `events`, and 1103 one on `audit_log`, with `CREATE INDEX CONCURRENTLY` (typically 10–30 s per 10 million events each, 5–15 s per 10 million audit entries), without blocking reads or writes; each build first waits for every transaction older than it, on any table, so avoid running them next to a long `pg_dump` or reporting query. 1102 and 1104 take ACCESS EXCLUSIVE locks on `events` and `audit_log` (blocking their reads and writes) for milliseconds; they set a 10 s `lock_timeout`, so behind a long transaction they fail instead of stalling every later query, and `rustdrive migrate` can simply be run again. If a concurrent build was interrupted, 1102 or 1104 rebuilds that index under its exclusive lock, blocking reads and writes of the table for the build. Each file's header states its cost.

Migrations 1105–1108 add the shard's tenant gate (phase-8 tenant sharding): `tenant_residency`, back-filled `active` for every tenant (one row per tenant, milliseconds), the functions `rustdrive_enter_tenant` and `rustdrive_gate_tenant`, the shard identity functions, and read grants on `tenant_residency` and `schema_meta` for `rustdrive_audit_writer`. They take no lock beyond creating the table and its `tenants` trigger. See [sharding](ops/sharding/README.md).

Migrations 1120–1123 add the tenant mover's database side (phase-8 tenant sharding): the checksum and sequence helpers `rustdrive_move_checksum` and `rustdrive_advance_sequence` (the latter only for `events.seq` and `credit_ledger.id`), a trigger on `tenant_residency` that allows only a move's state transitions to every role but the owner and records `ever_served` and `departed_at` itself, `rustdrive_purge_departed_audit` with the audit tables' `DELETE` triggers that admit only it ([audit.md](audit.md#tenant-moves)), and a multipart-part trigger that records no orphan object for a tenant the shard does not serve. Two new `tenant_residency` columns with constant defaults (no rewrite), one `UPDATE` of one row per tenant and function definitions, milliseconds; adding the columns and recreating the audit triggers take short ACCESS EXCLUSIVE locks on `tenant_residency`, `audit_log` and `audit_checkpoints` under a 10 s `lock_timeout`. An audit chain is never purged less than an hour after its tenant left a shard, whatever `move.source_retention_hours` says.

Migrations 1200–1206 add the online tenant move's database side (phase-9 online tenant move): `move_replication` (each shard's record of the online moves it takes part in), replica-only triggers that mark replicated events `moved_in` and log the rows a move applied (`move_applied_keys`, unlogged), `tenant_residency.claims_paused_at`, `move_markers`, and `rustdrive_grant_replication()`, which grants the operator-created `rustdrive_replication` role `SELECT` on the published tables (nothing when the role does not exist; run `SELECT rustdrive_grant_replication();` as the schema owner after creating it later). The replica-only triggers never fire in API or worker sessions. Creating the triggers takes a SHARE ROW EXCLUSIVE lock on each of the 56 published tables (blocking their writes until the migration commits) under a 2 s `lock_timeout` per table, and the new column a short ACCESS EXCLUSIVE lock on `tenant_residency` under a 10 s one: behind a long transaction the migration fails and `rustdrive migrate` can simply be run again. Because 1202 locks the tables one after the other, a run that keeps waiting can hold writes to the tables it locked first for up to about 2 minutes before it fails; run it at a quiet time. Migration 1206 gives `access_keys` and `confirmation_tokens` (keyed without `tenant_id`) a unique index on `(tenant_id, <key>)` as their replica identity, which a row-filtered publication needs to replicate their updates and deletes; the builds hold those tables' writes for milliseconds to seconds. Catalog migration 1240 adds the online steps and columns to `tenant_moves` (milliseconds). See [online moves](ops/sharding/online-moves.md).

Create the database with a UTF-8 collation (`en_US.UTF-8` or similar; the default of the official PostgreSQL images). Search's `name ~ "..."` folds case as the collation does: under `C` or `POSIX` only ASCII letters fold, so `name ~ "ÉTÉ"` would miss `été.txt`.

## Shutdown

On SIGTERM or SIGINT:

1. `/readyz` answers 503 at once, for every role (on the observability listener and on the api, mcp and sites listeners).
2. Listeners keep serving for `shutdown.readiness_grace_seconds`, so load balancers stop sending traffic. With the Helm chart, a pod first sleeps in `preStop` for the same time, so its endpoints are removed before the process sees the signal and a rolling restart sends no new request to a stopping pod (checked by the chaos harness's `rollout` fault, [chaos.md](ops/chaos.md)).
3. Listeners stop accepting; in-flight requests get up to `shutdown.drain_seconds` to finish. Open change streams (`GET /v1/changes/watch`) end at this point instead of holding the drain; clients reconnect to another node with `Last-Event-ID`.
4. The process exits with status 0, or 1 if the drain period ran out. The observability listener (`/metrics`, `/healthz`, `/readyz` at 503) serves until then.

## Logs

Logs go to stderr, one JSON object per line by default, with timestamp, level, message, `role`, `node`, the fields of the enclosing spans (for requests the request ID and tenant) and, inside a trace, `trace_id` and `span_id` (see [observability](ops/observability.md#logs)). Every response carries an `x-request-id` header. A client may send its own (up to 64 characters of letters, digits, `-`, `_`, `.`); anything else is replaced. Logs never contain `Authorization` or `Cookie` header values, query strings, secrets or file content.

## KMS

The KMS holds the master key. It wraps each tenant's KEK and secrets (`kms.key_id`) and signs audit checkpoints with Ed25519 (`kms.signing_key_id`). Key material and tokens never appear in logs, errors or debug output.

If the KMS settings are unusable (a missing setting, an unreadable key file, a key file others can read), the api role still starts: it logs the problem once at startup, and every request that needs the KMS answers `503 unavailable`. The same happens while Vault is unreachable.

### `vault-transit` (production)

Settings: `kms.backend = "vault-transit"`, `kms.vault_addr`, `kms.vault_mount` (default `transit`), and the token in `RUSTDRIVE_KMS__VAULT_TOKEN` or the file named by `kms.vault_token_file`. Works with HashiCorp Vault and OpenBao.

Rustdrive does not create mounts or keys. Provision them once:

```sh
vault secrets enable -path=transit transit
vault write -f transit/keys/rustdrive-master type=aes256-gcm96   # kms.key_id
vault write -f transit/keys/rustdrive-audit type=ed25519         # kms.signing_key_id
```

The token's policy needs `update` on `transit/encrypt/rustdrive-master`, `transit/decrypt/rustdrive-master`, `transit/sign/rustdrive-audit` and `transit/random/*`, and `read` on `transit/keys/rustdrive-audit`. Wrapped values are Vault ciphertexts (`vault:v<N>:...`), so rotating the master key in Vault (`vault write -f transit/keys/rustdrive-master/rotate`) keeps older wrapped values readable. Never delete a key version that wrapped values still use; that destroys every tenant whose KEK it wraps.

The signing key works differently. Audit checkpoints store a bare signature with no key version, so Rustdrive always signs with version 1 of `kms.signing_key_id` and returns that version's public key for verification. Rotating the signing key in Vault has no effect, and trimming version 1 (`min_available_version`) breaks signing and `admin audit verify`. To replace the signing key, create a new key under a new name and set `kms.signing_key_id`, but only after you have recorded the old public key: checkpoints signed by the old key verify only against it.

`kms.vault_addr` must point straight at a node that answers requests, normally the active node or a load balancer in front of it. Rustdrive never follows HTTP redirects, because a redirect would carry the token and the key material to another host. A standby node's `307` redirect therefore fails with `500 internal`. A decrypt that names a key Vault does not have (for example a mistyped `kms.key_id`) also fails with `500 internal`, while altered or foreign ciphertext fails with `integrity`.

### `local-file` (development and tests only)

Settings: `kms.backend = "local-file"` (the default) and `kms.local_key_file`. The file holds 32 random bytes as 64 hex characters and must be readable by its owner only (mode `0600` or stricter); a file others can read or write is refused. The permission check and the read use the same open handle, so the file can't be swapped between them. Create one with:

```sh
(umask 077 && openssl rand -hex 32 > rustdrive-master.key)
```

The wrapping and Ed25519 signing keys for every key id are derived from that one secret, so losing the file loses every tenant's data, and anyone who can read it can decrypt everything. Do not use it in production.

### Testing the adapters

`cargo test -p rustdrive-kms` runs the shared adapter suite on `local-file`. It also runs on `vault-transit` when `RUSTDRIVE_TEST_VAULT_ADDR` and `RUSTDRIVE_TEST_VAULT_TOKEN` are set, e.g. to the compose Vault (`http://127.0.0.1:28200`, token `rustdrive-dev-root`). The suite mounts its own transit engine at `rustdrive-kms-test` and creates its keys if they are missing, so the token must be allowed to do that. CI's `test` job sets both against a dev-mode Vault service, so the vault-transit leg runs on every pull request ([ci.md](ci.md)).
## Background jobs

Worker nodes (`--role worker`) run durable jobs from the `jobs` table and the periodic singleton tasks. Any number of worker nodes may run; they coordinate only through PostgreSQL.

- **Claims and leases.** A worker claims the oldest due job with `FOR UPDATE SKIP LOCKED`, so each job is claimed by one worker. The claim is a lease of `jobs.lease_seconds`, renewed by a heartbeat every third of the lease while the job runs. If a worker dies, its job becomes claimable again once the lease expires; if a worker finds its job taken over, it abandons it without recording anything. A worker whose heartbeats fail (database unreachable) abandons the job once less than one heartbeat interval of the lease is left, before another worker may reclaim it, so a job never runs on two workers at once. Handlers must still be idempotent: an abandoned attempt may have done part of its work.
- **Concurrency.** A worker runs at most `jobs.concurrency` jobs at once. Each job kind also has a cluster-wide cap on running jobs, set where its handler is registered (`crates/bin/rustdrive/src/wiring/jobs.rs`) and overridable with `jobs.kinds.<kind>.max_running`; claims of the same kinds are serialized with a transaction-scoped advisory lock, so the cap holds across nodes.
- **Retries.** A failed attempt is retried with exponential backoff (10 s, doubling, at most 1 h) until the kind's maximum attempts (`jobs.kinds.<kind>.max_attempts`, else `jobs.max_attempts`) are used up; then the job is dead-lettered with its last error. Code that enqueues a job may set a lower limit for it. A failure the handler marks permanent dead-letters at once, and a job whose lease expires on its last attempt (its worker crashed or was cut off) is dead-lettered with the error `lease expired on the last attempt` instead of being retried. `webhook.deliver` (one webhook delivery attempt) defaults to enough attempts for the backoff to span `webhooks.failure_window_hours` (33 for 24 h): an outage of Pyloros, the KMS or the database that long loses no delivery, and when its attempts run out the delivery is marked `abandoned` and the job dead-lettered with the cause.
- **Dead letters.** `GET /v1/admin/jobs?state=dead` lists dead jobs and `POST /v1/admin/jobs/{jobId}/requeue` puts one back in the queue with fresh attempts. Both need the `rustdrive:admin` scope and the `drive.admin.jobs` permission; a requeue is audited (`admin.job_requeued`).
- **Singletons.** Each singleton task (trash purge, upload expiry, change-feed event purge, quarantine sweep, audit writer, checkpoints, and with phase 5 the webhook dispatcher and the delivery and hook-run retentions) runs on the one worker node that holds its PostgreSQL session-level advisory lock; the others stand by and take over at their next interval once the holder stops or its database session ends. A held singleton keeps one connection of the lock pool checked out, so size `database.lock_connections` for the registered singletons + 4 (departed purge, replication janitor, audit writer, one spare).
- **Trash purge.** The `trash.purge` singleton runs every 15 minutes. It permanently deletes what was trashed more than `drive.trash_retention_days` ago, oldest first and one trashed item (with its subtree) at a time, releases the deleted versions' blob references, and records an audited `file.deleted` with no actor and `reason: trash_retention`. An item restored in the meantime is skipped. An item inside a purged folder that was trashed on its own is not deleted with the folder: it stays in the trash, moved to the drive root, until its own retention expires.
- **Large deletes in parts.** A permanent delete, emptying the trash and the trash purge delete at most 500 nodes per transaction, leaves first, so none holds the tenant's gate (and an online move's fence) for its whole run (phase 9 design L16). Each committed part records its own audited `file.deleted` naming the item, with the nodes it removed and `partial: true` until the last part; emptying the trash records one per item (`reason: trash_emptied`) and then `trash.emptied`. After every part the tree, the blob reference counts and the relationship outbox are consistent. An item a first part did not finish is kept in the trash, marked purging (`nodes.purging`): restoring it answers 409 `conflict`, and if the delete stops between two parts, the purge's next run finishes it whatever its age (`reason: delete_resumed`), as does deleting it or emptying the trash again. A node trashed with its folder and then deleted on its own stays inside the folder's trash item while it is purging; restoring the folder answers 409 `conflict` until that delete has finished. Each part first checks that no legal hold keeps anything left in the item ([retention](retention.md)): a hold placed between two parts stops the delete there, and the item stays in the trash, purging, until the hold is lifted. Permanently deleting a large *live* folder first moves it to the trash in one statement, as long as trashing it would take; trashing, restoring and moving a large folder are not split into parts.
- **Relationship delivery.** The `rebac.outbox_relay` singleton (every second, only with a ReBAC backend) retries relationship writes the request path could not deliver, the `rebac.backfill` singleton (every 5 minutes) enqueues the relationships of phase-1 data, resumably, and the `rebac.outbox_prune` singleton (hourly) deletes delivered and cancelled entries after 7 days ([relationship delivery](authz.md#relationship-delivery-outbox)). Alert on the relay's `singleton tick failed` warning: it means Pyloros rejected batches, now `failed` in `relationship_outbox`, which an operator must look at. Switching `authz.backend` from `postgres` to `pyloros` delivers a backlog first; see the same section for how long that takes.
- **Protocol cleanup (phase 4a).** The `dav.lock_sweep` singleton (every 5 minutes) deletes expired WebDAV locks; expired locks are already ignored when read, so it only bounds the table. The `s3.multipart_expiry` singleton (every 15 minutes) aborts S3 multipart uploads older than `s3.multipart_expiry_hours` and deletes their staged parts. It also deletes the staged objects of parts whose rows went another way: a trigger records every deleted part (`s3_multipart_orphans`), including those dropped when a bucket's root folder is deleted for good, and the singleton deletes each recorded object, then the record. Both run on every worker and count among the singletons in the `database.lock_connections` sizing above: two more held connections.
- **Decentralized storage and publishing (phase 6).** The job kinds `ipfs.pin`, `ipfs.unpin`, `arweave.upload`, `arweave.poll`, `audit.anchor`, `site.build` and `site.unpublish` and the singletons `ipfs.orphan_sweep` (hourly), `audit.anchor_scan` (every minute), `sites.ipns_republish` (every 12 hours) and `confirmations.purge` (hourly; deletes confirmation tokens a day past expiry) are registered on every worker. `ipfs.pin`, `ipfs.unpin` and `ipfs.orphan_sweep` run as described in [IPFS storage](storage/ipfs.md) (cluster-wide cap 4 on each job kind); until the other streams land their jobs are retried and their singletons do nothing, except `confirmations.purge`. The four singletons count among the `database.lock_connections` sizing above.
- **Scale and operations (phase 7).** The singletons `blob.gc` (every 5 minutes), `blob.reconcile` (every 6 hours) and `audit.verify` (every 15 minutes) are registered on every worker and count among the `database.lock_connections` sizing. The two GC singletons follow `gc.mode` and keep blobs that phase-6 copies still need ([blob GC](ops/gc.md)). `audit.verify` verifies every tenant's audit chain from where its last run stopped and counts failures in `rustdrive_audit_verify_failures_total{reason}` ([periodic verification](audit.md#periodic-verification)).
- **Quotas and usage metering.** Every operation that stores or deletes versions, and every resumable upload, changes the tenant's and the uploader's usage counters in its own transaction ([quotas](quotas.md)). The singletons `quotas.plan_sync` and `usage.reconcile` (one per shard each, like `trash.purge`) add two to the `database.lock_connections` sizing; the default `32` leaves room for them. A new tenant's first plan sync is queued as a `quotas.plan_sync_tenant` job.
- **Retention and legal hold.** The database refuses to delete content under a legal hold, or to erase the keys that make it readable, whatever the application asks: such a statement fails with SQLSTATE `RD002`, which the API answers as `409 retained`. Every deletion reads the tenant's `tenant_retention` row first; with no hold it goes no further. A deletion waits for a hold that is being placed, and placing a hold waits for the tenant's deletions in flight. The `versions.prune` singleton, once it is there, adds one to the `database.lock_connections` sizing; the default `32` leaves room for it.
- **Tenant sharding (phase 8).** Each worker runs `tenants.departed_purge` (hourly) on the lock of each shard it serves: it deletes the rows of tenants that moved away more than `move.source_retention_hours` ago, without blob-store calls, and counts among that shard's `lock_connections` sizing. With more than one shard, every worker also runs the `tenants.mover` singleton (every 5 seconds) on a lock in the catalog's database, on a 2-connection lock pool of its own: one holder for the installation claims and runs the recorded tenant moves and resumes those whose process died, once their lease expires ([tenant moves](ops/sharding/moves.md)). With more than one shard, each worker also runs `moves.replication_janitor` (every 10 minutes, phase 9) on the lock of each shard it serves: it drops the replication objects of online moves that no longer run and reports them in `rustdrive_tenant_move_orphaned_objects` ([online moves](ops/sharding/online-moves.md#safety)).
- **Shutdown.** On a stop signal a worker claims nothing more, lets running jobs and ticks finish within `shutdown.drain_seconds`, and releases its singleton locks. A job cut off by the drain deadline is picked up by another worker after its lease expires.

## Event bus

A transaction that appends events sends a Postgres `NOTIFY` on the `rustdrive_events` channel after it commits, carrying only the highest event `seq` it wrote; a failed `NOTIFY` is logged and loses only that wake-up. A process that follows the bus (the API's ReBAC decision cache, see [authz.md](authz.md#decision-cache), the access-key revocation follower and the change streams) holds one `LISTEN` connection from its pool for its lifetime, shared by all of them, so count it in `database.max_connections`. When that connection drops, the process reconnects with a backoff of 100 ms doubling to 5 s and re-reads the event log from the last position it read, so no change is missed. A connection pooler in front of PostgreSQL must run in session mode for `LISTEN` to work.

The change stream (`GET /v1/changes/watch`, [docs/api/changes.md](api/changes.md#live-stream)) is `text/event-stream` held open for up to `changes.watch_max_seconds`. A proxy in front of the api role must not buffer it (the response carries `X-Accel-Buffering: no`; elsewhere disable response buffering for that path) and its read timeout must exceed `changes.watch_keepalive_seconds`.

## Uploads

- **Simple uploads** (`POST /v1/files?uploadType=media`) take at most `upload.simple_max_bytes` (413 above, pointing to resumable uploads). The body is hashed and the target checked in a short transaction; unless the tenant already stores the content (dedup by tenant locator, nothing is written again), it is then encrypted under the convergent DEK (a random DEK below a confidential folder), staged and copied to the upload's own blob key with no transaction open. A second short transaction checks the target again and commits the blob, version, node and event; a copy the commit did not use (a concurrent upload of the same content won, or the commit failed) is deleted. No upload holds a database transaction, and so the tenant's gate, across staging or copying (the commit transaction checks the copy with one HEAD under the object-key lock, and copies it again only if a sweep deleted it meanwhile), which keeps an online move's fence from starving under load. Large deletes run in parts for the same reason (see **Large deletes in parts** above).
- **Resumable uploads** (tus 1.0 with `creation` and `termination`, `/v1/uploads`) take at most `upload.max_bytes`. Every chunk but the last must be a multiple of 5 MiB (`Rustdrive-Chunk-Multiple`); a chunk at the wrong offset is 409 `offset_mismatch`, and another user's upload is 404. Upload state (offset, multipart parts, and the SHA-256 and encryptor checkpoints sealed under the tenant KEK) is in PostgreSQL, so any API node takes the next chunk. One request at a time appends to an upload: a second `PATCH` while a chunk streams gets 409 `conflict`. A chunk streams under a short lease (60 seconds, renewed while it streams), not under a row lock or an open transaction, so a slow client holds no database connection; a client that stalls for longer than the lease loses the upload to its retry. The final chunk uploads the last part and saves the upload as committing; if that save fails, the previous offset stands and the client resends the final chunk. The commit then completes the staging object, copies it to the upload's blob key and commits in a short transaction; if the commit fails (for example a name conflict, the depth limit or a database error), the copy is deleted, the bytes stay staged, and `HEAD` or an empty `PATCH` at the final offset retries the commit. A pre-commit hook that rejects the upload ends it instead: the final `PATCH` answers 422 `hook_rejected` and the staged bytes are deleted. Once committed, `HEAD` and the final `PATCH` carry `Rustdrive-File-Id`.
- **Expiry.** The `upload.expiry` singleton (worker role, every 5 minutes) removes uploads older than `upload.expiry_hours`, whatever their state: it aborts the multipart upload, deletes the staging object and any copy a failed commit left behind, and deletes the row. An upload whose cleanup fails is reported in the singleton's error log (upload and tenant ids) and retried at the next run; it does not hold up the others. A completed upload's row is kept until then so a client can still read its result with `HEAD`. The worker role therefore needs the `blob.*` settings.
- **Metrics.** `rustdrive_upload_bytes_total{interface}` counts the request body bytes upload handlers read on the node, simple and resumable (`api`), file-request uploads (`share`), S3 `PutObject` and `UploadPart` (`s3`), WebDAV `PUT` (`dav`), and the content of the MCP `upload_file` tool (`mcp`).
- **Failed commits.** A simple upload copies its staged object to the blob key only after every check that can refuse it passed, right before committing. If the commit itself then fails, a copy of confidential content is deleted; a copy at a keyed (content-derived) key stays, because a concurrent upload of the same content may be writing the same key, and the next upload of that content overwrites and reuses it.

## Upload hooks

- **Pre-commit.** Every upload path (REST simple and resumable, S3, WebDAV, MCP, file requests) runs the tenant's enabled `pre_commit` bindings that match the upload (folder subtree, MIME type, size) after the bytes are received (in memory, staged or stored, depending on the path) and before the commit transaction, in priority order, each within `hooks.pre_commit_budget_ms`; the upload waits at most 1 s more per run for a hung hooks role. The first rejection is 422 `hook_rejected` with the hook's reason. A run that fails (trap, limit, timeout, a crashed or unreachable hooks role, or writes outside what the hook may write) rejects with a generic reason unless its binding fails open. Every run gets a `hook_runs` row, and every rejecting or failing run a `hook.failed` event, in their own transaction; an accepted run's metadata (`hook.<name>`), labels (existing catalog labels only) and annotations are committed with the version. The run rows are written before the commit, so an accepted upload whose commit then fails leaves rows naming a node and version that never existed.
- **Post-commit.** The commit enqueues one `hook.post_commit` job per version when the tenant has an enabled `post_commit` binding; a file-request upload's job is enqueued when its virus scan releases it, so no hook reads unscanned content (cluster-wide cap 4, `jobs.kinds."hook.post_commit".*` overrides it). The worker runs each matching binding within `hooks.post_commit_budget_ms` and writes its results, run row and `hook.completed` in one transaction, or records `hook.failed` and retries the job with the queue's backoff. A binding that already completed for the version is not run again, so a retry never writes twice. A file trashed or deleted meanwhile is skipped. A version that is no longer the file's current one when its job runs (jobs run concurrently and are retried in any order) gets its annotations but no metadata or labels, so a late job never overwrites what describes newer content.
- **Reads.** A run reads the decrypted upload through the caller (from memory, the staged object, or the stored blob), at most `hooks.max_read_bytes` per run; `http-fetch` goes through the egress guard with the tenant allowlist. A hook's `log` lines never reach the server's log, since they may quote file content; a test run (`POST /v1/hooks/{id}/test`) returns them.

## Virus scanning

Files uploaded through a file request are committed quarantined (`nodes.quarantined`) and scanned by the `virus_scan` job on the worker role (cluster-wide cap 4 running scans, `jobs.kinds.virus_scan.*` overrides it). Until the scan passes, the file does not exist for anyone: listings, node lookups, downloads, copies of its folder and node access skip it (404), and an upload of the same name next to it gets 409 `name_conflict`.

- **Scanner.** `virus_scan.backend = "clamav"` streams the decrypted content to clamd (`virus_scan.clamd_addr`) with `INSTREAM`, in frames of at most 64 KiB; the worker holds at most one encryption segment of the file in memory. `fake` flags only the EICAR test string and is refused at startup unless `virus_scan.allow_fake` is set.
- **Clean.** The quarantine is cleared and `file.created` is written in one transaction; the file appears in listings and the change feed.
- **Infected.** The file, its version and its blob reference are deleted, and an audited `file.infected` (node, name, signature) is written in the same transaction. It is never in the change feed.
- **Scanner down or slow.** A scan that cannot reach clamd, gets an error from it, or has one step (connecting, sending a chunk, waiting for the verdict) exceed `virus_scan.timeout_seconds` fails the attempt; the job retries with backoff and the file stays quarantined. Once the attempts are used up the job is dead-lettered; requeue it when clamd is back (before `virus_scan.quarantine_max_age_hours`). The deadline is per step, so a large file streamed steadily is not cut off; the verdict wait is bounded by clamd's own `MaxScanTime`, which must stay below `virus_scan.timeout_seconds`.
- **Unscannable content.** Only a whole, complete stream can come back clean: a reply after clamd stopped reading early counts only if it is a refusal or a detection. A file larger than `virus_scan.max_stream_bytes` or clamd's `StreamMaxLength`, or one whose scan clamd cut short at one of its limits (`MaxScanTime`, `MaxRecursion`, `MaxFiles`, `MaxFileSize`, `MaxScanSize`, archive and embedded-file limits; reported as `Heuristics.Limits.Exceeded.*`), is never released: its job is dead-lettered at once and the file stays quarantined until the sweep deletes it. clamd must run with `AlertExceedsMax yes`: without it, clamd answers `OK` for a scan it stopped early. Keep clamd's `StreamMaxLength`, `MaxFileSize` and `MaxScanSize` at or above `virus_scan.max_stream_bytes`, and `virus_scan.max_stream_bytes` at or above `file_requests.max_file_bytes` (startup checks the latter). The compose clamd sets the three sizes to 1 GiB, `MaxScanTime` to 300 s, `AlertExceedsMax` and `AlertEncrypted` (`CLAMD_CONF_*` variables).
- **Encrypted files.** With `AlertEncrypted yes` (compose), clamd reports archives and documents it cannot decrypt as `Heuristics.Encrypted.*`: such an upload is deleted like an infected one (audited `file.infected` with that signature), since its content cannot be scanned. Without it, they would be released unscanned.
- **Quarantine sweep.** A quarantined file is invisible but keeps its blob, its storage and its name (an upload of the same name next to it gets 409 `name_conflict`). The `virus_scan.sweep` singleton (every 15 minutes) deletes files still quarantined `virus_scan.quarantine_max_age_hours` after they were uploaded, with their versions and blob references, and writes an audited `file.quarantine_expired` (node, name, parent, uploader) that is never in the change feed. To keep such a file, requeue its `virus_scan` job before then.
- **Testing.** `cargo test -p rustdrive-clamav` runs the adapter against a scripted clamd; with `RUSTDRIVE_TEST_CLAMD_ADDR=127.0.0.1:23310` it also runs against the compose clamd (EICAR flagged, a clean multi-MiB stream passes), with `RUSTDRIVE_TEST_CLAMD_STREAM_MAX_BYTES` set to clamd's `StreamMaxLength` it checks that a longer stream is refused, and with `RUSTDRIVE_TEST_CLAMD_MAX_FILE_BYTES` set to the `MaxFileSize` of a clamd running with `AlertExceedsMax` that a larger file is unscannable, not clean. CI's `clamav` job runs them against clamd with an EICAR-only signature database ([ci.md](ci.md)).

## Rate limits

Anonymous actions are limited per client: wrong share-link passwords (per link and client, `links.password_attempts_per_minute`, and per link from every client, `links.link_password_attempts_per_minute`) and opens of unknown or gone share-link tokens (per client, `links.failed_opens_per_minute`). A client is its IPv4 address, or the /64 network of its IPv6 address, since one IPv6 host usually holds a whole /64. A permit is taken when the attempt arrives, before its password check, so concurrent attempts cannot pass a limit together; a right password gives its permit back. Each limited key has one fixed window of a minute in the catalog's `rate_limits` table (`rustdrive_catalog`, catalog migration 1152; the shard's older table of migration 0420 is no longer written, and shard migration 1210 drops it: see [upgrade notes](ops/upgrades.md)), shared by every api node of every shard, so a limit holds whichever node a client reaches; across a window edge up to twice the limit can pass. While a rolling upgrade to the release that moved the windows to the catalog runs, older api nodes still count in the shard's table, so a client can get each budget once per table: upgrade the api nodes stop-before-start, or accept up to twice the limits for the length of the rollout. Refused attempts count too, so a client hammering past its limit stays blocked until the window ends. A node also remembers up to 10,000 keys it saw blocked until their window ends and answers them without a query. A blocked request answers 429 `rate_limited` with `Retry-After` (the seconds left in the window). Expired windows are deleted by the next request after a minute. Password checks are also bounded per process (`links.max_concurrent_password_checks`), so a flood of failed opens costs at most that many Argon2id runs at once. The client address is the peer address, or behind a proxy listed in `api.trusted_proxies` the right-most `X-Forwarded-For` hop that is not a trusted proxy: list every proxy in front of the API, or all clients behind an unlisted one share its address and its limits. See [docs/api/share-links.md](api/share-links.md).

## MCP

The mcp role serves MCP over streamable HTTP at `POST /mcp` on `mcp.listen`, for AI agents. It runs stateless with JSON responses: no `Mcp-Session-Id`, no server-initiated messages, so any mcp node answers any request and a load balancer needs no sticky routing. rmcp's `Host` and `Origin` checks are off because every request needs a bearer token; put the role behind the same TLS proxy as the api role.

- **Tokens.** Every `/mcp` request needs an access token whose `aud` is `mcp.audience` (`rustdrive-mcp`, the `/mcp` resource that `deploy/pyloros/setup.py` registers), verified against `identity.issuer` like api tokens. Tokens for the api's audience are 401 here, and mcp tokens are 401 on the api. The tenant and roles come from the token exactly as for REST; missing role claims or an unreachable dependency answer 503, never a denial or an allow.
- **Discovery.** `GET /.well-known/oauth-protected-resource/mcp` (no token) is the role's protected-resource document (RFC 9728): `resource` is `mcp.resource_url`, `authorization_servers` is `[identity.issuer]`, and `scopes_supported` lists `rustdrive:read`, `rustdrive:write` and `rustdrive:share`. A 401 names it: `WWW-Authenticate: Bearer resource_metadata="<document URL>"`, plus `error="invalid_token"` when a token was refused. MCP clients register with Pyloros dynamically, so Pyloros needs `OAUTH_DCR_ENABLED=true` (see [pyloros.md](pyloros.md)).
- **Tools.** The catalog (`crates/interfaces/mcp/src/catalog.rs`) names each tool's scope: read tools need `rustdrive:read`, write tools `rustdrive:write`, sharing tools `rustdrive:share`. The tools, resources and how clients connect are in [mcp.md](mcp.md).
- **Secrets in logs.** Tool arguments and results can hold secrets: `create_share_link` takes a link password, and `create_share_link` and `create_file_request` return a URL holding the link or request token, which the server otherwise keeps only as a hash. rmcp logs every request and response at `debug`, so the process caps rmcp at `info` even under `RUST_LOG=debug` (`crates/bin/rustdrive/src/logging.rs`). A proxy or agent-side log in front of `/mcp` must not record request or response bodies either.
- **Health.** `/healthz` and `/readyz` on `mcp.listen` check the same dependencies as the api role.
- **Proxy.** On a host shared with the api role, route `/mcp` and `/.well-known/oauth-protected-resource/mcp` to the mcp role, and `/.well-known/oauth-protected-resource` (and the rest) to the api role: each document must come from its own role, or an MCP client following the 401 finds the other resource's document and refuses it.

The api role serves its own protected-resource document at `GET /.well-known/oauth-protected-resource` when `identity.resource_url` is set, naming `identity.issuer` and the CLI's client (`identity.cli_client_id`); `rustdrive login --server <url>` reads it. `GET /v1/me` describes the caller (subject, tenant, roles, permissions, scopes).

## Sites

The `sites` role serves published folder snapshots at `https://<slug>.<sites.domain>` (phase 6). Serve it from another registrable domain than the app (the public suffix list decides: `sites.example.com` next to `app.example.com` shares `example.com` and is refused, `rustdrive-sites.example` next to `drive.example.com` is not), so a site's scripts can never read or set the app's cookies. Development and CI use `sites.localhost`: browsers resolve every `*.localhost` name to the loopback address, and it is another registrable domain than `localhost`. Paths, listings, the SPA fallback, caching and the DNS setup are in [sites.md](sites.md).

- **DNS and TLS.** Production needs a registered domain with a wildcard record (`*.rustdrive-sites.example`) pointing at the role and a wildcard certificate, terminated by the reverse proxy. Choosing and registering that domain is a ROADMAP follow-up; until it is done the role is for development and CI only.
- **Headers.** No `Set-Cookie`, ever; each site's `Content-Security-Policy` (`sites.default_csp` by default), `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer` and `Cross-Origin-Resource-Policy: same-site`.
- **Unpublishing.** Lookups are cached for `sites.cache_seconds`, so an unpublished site stops serving on every node within that delay (60 s at most).
- **Plaintext.** Files are decrypted and streamed for each request; RustFS holds only ciphertext, so no presigned URL can serve a site. Publishing is the one way plaintext leaves Rustdrive: it needs `drive.site.publish`, manage access to the folder and a confirmation token from a preview.
- **Publishing.** `POST /v1/folders/{folderId}/site` without a token answers a preview (file count, bytes, skipped files, URL, the public notice, and for Arweave the cost and the permanence notice) and creates nothing; the same request with the preview's token publishes an immutable snapshot of the folder's live files (`201`). Trashed files, shortcuts and files whose name no URL path can carry are skipped and counted; quarantined files are invisible and never included; a file uploaded with a `Content-Type` longer than 255 bytes is served with the type its extension implies (else `application/octet-stream`). A token is refused (`409 confirmation_invalid`) once the folder's files changed, and for Arweave once the gateway's price moved since the preview (the confirmation prices the folder again and the cost is bound into the token): preview again and confirm the new cost; a slug used by any tenant is `409 slug_taken`; IPFS and Arweave snapshots above `sites.max_files` or `sites.max_total_bytes` are `413`. Edits after publishing change nothing until the folder is republished, which takes a new snapshot. `DELETE` on the same path unpublishes: a Rustdrive site stops serving within `sites.cache_seconds`, an IPFS site is unpinned and its IPNS name pointed at an empty directory by the `site.unpublish` job, and Arweave content stays reachable forever. Both are audited (`site.published`, `site.unpublished`). `GET /v1/sites` lists the caller's sites (every site of the tenant for an admin).
