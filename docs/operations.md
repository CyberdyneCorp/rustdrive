# Operating Rustdrive

How to run the `rustdrive` binary: commands, roles, configuration, health checks and shutdown.

## Commands

| Command | What it does |
| --- | --- |
| `rustdrive serve --role <roles>` | Runs the listed roles in this process. Add `--migrate-on-start` to apply pending migrations instead of refusing to start. |
| `rustdrive migrate` | Applies pending database migrations in order. Running it again applies nothing. |
| `rustdrive version` | Prints the version. |

`--config <file>` (or `RUSTDRIVE_CONFIG`) names a TOML config file for any command.

## Roles

One binary runs every role. Each node is stateless, so roles scale independently.

| Role | Status in this build | What it serves |
| --- | --- | --- |
| `api` | Available | REST API, `/healthz`, `/readyz` |
| `worker` | Available | Background jobs (idle until phase 1) |
| `s3` | Phase 4a | S3-compatible API |
| `dav` | Phase 4a | WebDAV |
| `mcp` | Phase 4b | MCP server |
| `hooks` | Phase 5 | WebAssembly upload hooks |
| `sites` | Phase 6 | Published static sites |

An unknown role, an empty list, or a role from a later phase stops the process before it binds any port.

## Configuration

Sources, later ones overriding earlier ones:

1. Built-in defaults.
2. The TOML file from `--config`.
3. Environment variables named `RUSTDRIVE_<SECTION>__<KEY>`. Example: `RUSTDRIVE_API__LISTEN=127.0.0.1:9090` sets `api.listen`. Other `RUSTDRIVE_*` variables without `__`, such as `RUSTDRIVE_CONFIG`, are not settings and are ignored.

Unknown keys are rejected. Configuration errors name the setting, never its value.

### Secrets

`database.url` and `blob.secret_access_key` hold secrets. They are accepted only:

- from the environment (`RUSTDRIVE_DATABASE__URL`, `RUSTDRIVE_BLOB__SECRET_ACCESS_KEY`), or
- from a file named by `database.url_file` / `blob.secret_access_key_file` (a trailing newline is removed).

A secret written into the TOML file stops the process with an error. Secrets are never accepted as command-line arguments, and they are redacted from logs and debug output.

### Settings

| Key | Default | Required by | Purpose |
| --- | --- | --- | --- |
| `api.listen` | `0.0.0.0:8080` | | Address the api role listens on |
| `api.probe_timeout_ms` | `2000` | | Upper bound for one readiness probe |
| `database.url` | | api, worker | PostgreSQL connection string (secret) |
| `database.url_file` | | | File holding `database.url` |
| `database.max_connections` | `10` | | Pool size per process |
| `blob.endpoint` | | api | S3 endpoint of RustFS (or another S3-compatible store). Must be `https://` unless `blob.allow_http` is set |
| `blob.region` | `us-east-1` | | S3 region |
| `blob.bucket` | `rustdrive` | | Bucket holding blobs |
| `blob.access_key_id` | | api | S3 access key ID |
| `blob.secret_access_key` | | api | S3 secret key (secret) |
| `blob.secret_access_key_file` | | | File holding `blob.secret_access_key` |
| `blob.force_path_style` | `true` | | Path-style addressing; RustFS and MinIO need it |
| `blob.allow_http` | `false` | | Allow a plain `http://` endpoint. Development only |
| `identity.issuer` | | api | Pyloros OpenID issuer URL |
| `shutdown.readiness_grace_seconds` | `5` | | After a stop signal, keep serving with `/readyz` at 503 for this long |
| `shutdown.drain_seconds` | `30` | | Then wait at most this long for in-flight requests |
| `log.format` | `json` | | `json` (one object per line) or `pretty` |
| `log.level` | `info` | | `tracing` filter, e.g. `info` or `rustdrive=debug,info`. `RUST_LOG` overrides it |

## Health and readiness

Both endpoints are unauthenticated and served by the api role.

| Endpoint | Answers |
| --- | --- |
| `GET /healthz` | `200 {"status":"alive"}` while the process runs |
| `GET /readyz` | `200` when every dependency is ready; `503` with `"failing": [...]` naming each failing dependency; `503 {"status":"draining"}` during shutdown |

Dependencies checked by the api role: `database` (reachable and schema current), `blob_store` (bucket reachable with the configured credentials), `identity_provider` (Pyloros discovery document names the configured issuer). Responses never include versions, hostnames or error details; those go to the logs.

## Startup and the database schema

`serve` refuses to start when the database schema is behind the binary and tells you to run `rustdrive migrate`. If the database is unreachable at startup, the process starts anyway; `/readyz` reports `database` as failing until it is reachable and current.

## Shutdown

On SIGTERM or SIGINT:

1. `/readyz` answers 503 at once.
2. Listeners keep serving for `shutdown.readiness_grace_seconds`, so load balancers stop sending traffic.
3. Listeners stop accepting; in-flight requests get up to `shutdown.drain_seconds` to finish.
4. The process exits with status 0, or 1 if the drain period ran out.

## Logs

Logs go to stderr, one JSON object per line by default, with timestamp, level, message, the role span and, for requests, the request ID. Every response carries an `x-request-id` header. A client may send its own (up to 64 characters of letters, digits, `-`, `_`, `.`); anything else is replaced. Logs never contain `Authorization` or `Cookie` header values, query strings, secrets or file content.
