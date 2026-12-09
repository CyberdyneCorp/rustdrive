# Authentication

Every `/v1` request carries a Pyloros access token as `Authorization: Bearer <token>`. This page describes how Rustdrive verifies it and turns it into a caller: tenant, roles, permissions and scopes. Who may touch which drive or node is a separate question, answered by the authorization rule.

Code: `crates/adapters/auth-pyloros` (token verification and claim mapping), `crates/application/src/auth` (tenant selection, role → permission table), `crates/interfaces/http/src/auth` (extractors).

## Configuration

| Key | Dev stack value | Notes |
| --- | --- | --- |
| `identity.issuer` | `http://127.0.0.1:28000` | Must match the token's `iss` and the discovery document's `issuer` exactly |
| `identity.audience` | `rustdrive-api` | The access-token audience `deploy/pyloros/setup.sh` registers. The built-in default, `rustdrive`, does not match the dev stack |
| `identity.roles_client_id` | `RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID` from `deploy/.env.local` | Required. Without it token verification is disabled and every authenticated request gets `503` |
| `identity.jwks_cache_seconds` | `300` | |
| `identity.clock_skew_seconds` | `30` | |
| `identity.introspection_client_id`, `identity.introspection_client_secret` | `rustdrive-service` and its secret | Optional; both or neither |

All keys are listed in [operations.md](operations.md#configuration).

## Token verification

1. A JWT is verified locally with the issuer's signing keys, found through the discovery document's `jwks_uri`. The checks are: signature (asymmetric algorithms only, matching the key's type and its `alg`), `iss`, `aud`, `exp`, `nbf` (both with the clock skew), and the presence of `exp`, `iss`, `aud` and `sub`.
2. The key set is cached for `identity.jwks_cache_seconds`. A cached key is always used at once: when the cache has expired, it is refreshed in the background, so a slow or unreachable issuer never delays requests whose key is known. A token whose `kid` is not cached waits for one refresh, so a key rotation at the issuer is picked up at once.
3. Fetches run one at a time and at most once every 10 seconds, so forged key IDs cannot flood the issuer. A token whose `kid` is still unknown after a fetch that started after the request arrived is rejected. If the throttle prevented that fetch, the answer is `503 unavailable` with `Retry-After` set to the rest of the 10 seconds: the key may have just been rotated in, so the client should retry rather than log in again.
4. If the key set cannot be fetched, keys already cached keep working. Without a usable cached key, or for a token that is not a JWT, Rustdrive falls back to RFC 7662 introspection when introspection credentials are configured. An active introspection result must name the configured audience (and issuer, if present).
5. Issuer outages are not amplified by traffic. A failed discovery fetch is remembered for 5 seconds, and after a failed introspection request introspection is off for 5 seconds; meanwhile requests that need them get `503` without contacting the issuer. A failed JWKS or introspection request also marks the discovery document for refetching, so moved endpoints are picked up without a restart. Every opaque bearer token still costs one introspection request while the issuer is up; limiting unauthenticated request rates is left to the gateway.
6. Any rejection is `401 unauthenticated` with `WWW-Authenticate: Bearer`, the same for every reason; the reason is logged at debug level. An unreachable issuer with no usable key and no introspection is `503 unavailable` with `Retry-After`.

## Claims

| Claim | Use |
| --- | --- |
| `sub` | The caller |
| `org.id` | The default tenant |
| `orgs[].id` | Organizations the caller may select with `X-Rustdrive-Tenant` |
| `org_roles`, `org_permissions` | Roles and permissions per organization |
| `roles`, `permissions` | Fallback for the primary organization only |
| `scope` | `rustdrive:read`, `rustdrive:write`, `rustdrive:admin`; other scopes are ignored |

Pyloros writes roles as `<roles client id>:<name>`. Only roles whose prefix is `identity.roles_client_id` are accepted, and `<id>:member` becomes the product role `rustdrive:member`. A role from another client (for example `<other client>:admin`) is ignored. Permission names may be bare (`drive.admin.audit`) or carry the roles-client prefix; unknown names are ignored.

If a valid token carries none of `roles`, `permissions`, `org_roles` and `org_permissions` (Pyloros omits them when its role lookup failed), the caller is not treated as having no roles: every request gets `503` with code `role_claims_missing`, `Retry-After`, and a detail telling the client to refresh its token. Empty role claims are a normal answer: the caller then has no roles.

## Tenant selection

- Without `X-Rustdrive-Tenant`, the tenant is the token's `org.id`. A token with no organization gets `403 missing_org`.
- With the header, its value must be the primary organization or one of `orgs`; otherwise `403 forbidden`, whether or not the organization exists.
- Roles and permissions come from `org_roles` / `org_permissions` for the selected organization. Only the primary organization falls back to the global `roles` / `permissions`.

## Roles, permissions and scopes

Effective permissions are the role table's entries united with the token's permissions for the tenant (decision A4):

| Role | Permissions from the table |
| --- | --- |
| `rustdrive:admin` | `drive.create_shared`, `drive.admin.audit`, `drive.admin.keys`, `drive.admin.jobs` |
| `rustdrive:member` | `drive.create_shared` |
| `rustdrive:guest` | none; no personal drive |

Each route declares its scope and, where needed, its permission in the handler signature: `RequireScope<Read>`, `RequireScope<Write, CreateSharedDrive>`, `RequireScope<Admin, AdminAudit>`. The scope is checked first (`403 insufficient_scope`), then the permission (`403 forbidden`). A permission denial is recorded as an `authz.denied` event in the caller's tenant, which the audit log picks up; scope failures are not audited.

| Endpoints | Scope | Permission |
| --- | --- | --- |
| Reads (`GET` files, content, versions, trash, drives, changes) | `rustdrive:read` | |
| Writes (create, update, delete, upload, trash, restore, members) | `rustdrive:write` | |
| `POST /v1/drives` | `rustdrive:write` | `drive.create_shared` |
| `/v1/admin/audit/*` | `rustdrive:admin` | `drive.admin.audit` |
| `/v1/admin/keys/*` | `rustdrive:admin` | `drive.admin.keys` |
| `/v1/admin/jobs/*` | `rustdrive:admin` | `drive.admin.jobs` |

## Who am I and sign-in discovery

- `GET /v1/me` (scope `rustdrive:read`) describes the caller: subject, tenant, roles, effective permissions and the token's scopes. `rustdrive whoami` and the TUI show it (phase 4b, decision D-4b.5 C9).
- `GET /.well-known/oauth-protected-resource` (no token) is the api role's protected-resource document (RFC 9728), served when `identity.resource_url` and `identity.issuer` are set: `resource` is `identity.resource_url`, `authorization_servers` is `[identity.issuer]`, `scopes_supported` lists the REST scopes (`rustdrive:read`, `rustdrive:write`, `rustdrive:admin`; `rustdrive:share` is MCP-only) and `rustdrive_cli_client_id` is `identity.cli_client_id`. `rustdrive login --server` reads it.
- The mcp role publishes its own document at `/.well-known/oauth-protected-resource/mcp` for the `/mcp` resource, whose tokens carry `aud = mcp.audience`. Each audience is accepted only by its own role: an api token is 401 at `/mcp`, an mcp token is 401 on the api. See [operations.md](operations.md#mcp).

## Signing in from a terminal (CLI and TUI)

The CLI and the TUI sign in through `rustdrive_client::auth` (phase 4b, decision D-4b.5 C10), hand-written over the client's `reqwest`:

1. **Discovery.** `<server>/.well-known/oauth-protected-resource` (RFC 9728) names the issuer (`authorization_servers`) and the public client the CLI signs in as (`rustdrive_cli_client_id`); its `resource` must be the server asked (a trailing `/` ignored). `--issuer` and `--client-id` override them, and with both the server is not asked. The issuer's `/.well-known/openid-configuration` must name the same `issuer`. The server and every OAuth URL must be HTTPS, or HTTP on a loopback address: the server names the issuer and receives the access token, so `--server http://drive.example` is refused. The one exception is an explicit opt-in for test clients inside a cluster without TLS: `RUSTDRIVE_INSECURE_HTTP_HOSTS`, a comma-separated list of `host` or `host:port` entries (case-insensitive, exact match; a `host:port` entry allows that port only), also allows plain HTTP to those hosts, for every command and the token refresh. The kind chaos run's seed sets it to the api Service alone (`rustdrive-api:8080`, `loadtest/seed/seed.py --insecure-http`). Tokens travel to a listed host in the clear: never set it against a real deployment. Unset or empty, nothing changes.
2. **Device grant** (RFC 8628). The CLI asks for `openid profile email roles offline_access rustdrive:read rustdrive:write rustdrive:share` (not `rustdrive:admin`) unless told otherwise, shows the verification URL and user code, and polls the token endpoint at the issuer's interval (5 s by default, at least 1 s, 5 s longer after each `slow_down`). `access_denied`, `expired_token` or the code's lifetime running out end the login with an error, and nothing is stored.
3. **Refresh.** An access token within 60 s of its expiry is refreshed before use. A rotated refresh token is saved before the new access token is used, so a crash never loses the only valid one. The CLI and the TUI share the stored session, so a refresh holds an advisory lock file (`tokens.lock` beside `tokens.json`; a refresh waits up to 15 s for another one, then goes ahead), first adopts tokens another process stored since this one loaded them (and stops there when their access token is fresh), and after `invalid_grant` re-reads the store once more. Only a refresh token refused with nothing newer stored means signing in again; a session signed out meanwhile is not refreshed.
4. **Sign-out** deletes the stored session first, then revokes the refresh token (RFC 7009), so a failed revocation still leaves nothing on the machine.

Sessions are stored per server URL (a trailing `/` ignored) in the OS keychain (service `rustdrive`: macOS Keychain, Windows Credential Manager, the Secret Service elsewhere) when one answers, else in `$XDG_CONFIG_HOME/rustdrive/tokens.json` (default `~/.config/rustdrive/tokens.json`), written whole through a temporary file with mode 0600 in a 0700 directory. With `RUSTDRIVE_TOKEN_STORE=file` the keychain is left out and sessions are read from and saved to the token file only (scripts that sign in with a session of their own under a private `XDG_CONFIG_HOME`, as `loadtest/seed/seed.py` does). When a keychain answers, a session saved in the file while none did is still read, moves to the keychain on its next save, and sign-out clears both, so no plaintext refresh token is left behind. The client crate also keeps the tus upload resume cache in `$XDG_CACHE_HOME/rustdrive/uploads.json` and change-feed cursors in `$XDG_STATE_HOME/rustdrive/cursor-<tenant>[-<label>]` (defaults under `~/.cache` and `~/.local/state`).

## Tests

- `cargo test -p rustdrive-auth-pyloros` runs the verifier against a local fake issuer with generated keys: valid, expired, not yet valid, wrong audience or issuer, bad signature, `alg` confusion, rotated key, throttled unknown-kid refreshes, JWKS outage (failing and hanging), a moved JWKS, introspection, and the discovery and introspection back-off.
- `crates/interfaces/http/tests/auth.rs` covers tenant selection (primary, second and non-member organization), absent role claims, the role × endpoint table (including the permission denials) and the scope × endpoint table.
- `crates/bin/rustdrive/tests/support/issuer.rs` is a test issuer (discovery, a JWKS with a key generated at start, member tokens) for tests that run the real binary, and for the CI smoke job through the `test_issuer` example. The server verifies its tokens like Pyloros tokens ([ci.md](ci.md#smoke-tests)).
- Against a running Pyloros (skipped unless set): `RUSTDRIVE_TEST_PYLOROS_ISSUER=http://127.0.0.1:28000` checks that the live JWKS is fetched and a forged token is rejected. Add `RUSTDRIVE_TEST_PYLOROS_TOKEN=$(deploy/pyloros/login.sh member)` and `RUSTDRIVE_TEST_PYLOROS_ROLES_CLIENT_ID` (the service client ID) to verify a real token and its role. `RUSTDRIVE_TEST_PYLOROS_AUDIENCE` overrides the audience (default `rustdrive-api`).
- `crates/client/tests/auth.rs` runs the terminal sign-in against a mock OIDC server on a paused clock: discovery and its overrides, approval after `authorization_pending` and `slow_down` (with the exact polling intervals), denial, an expired code, a zero interval, metadata for another resource, an insecure server, refresh-token rotation (also two sessions over one store: the second adopts the first's rotation instead of presenting the spent token, and a rotation stored mid-refresh is adopted after `invalid_grant`), sign-out with revocation. The token stores (0600 file, keychain behind an in-memory mock, keychain with the file as fallback) and the refresh lock are unit-tested in `crates/client/src/auth/{store,lock}.rs`. With `RUSTDRIVE_TEST_PYLOROS_ISSUER` and `RUSTDRIVE_TEST_PYLOROS_CLI_CLIENT_ID` (`RUSTDRIVE_PYLOROS_CLI_CLIENT_ID` from `deploy/.env.local`) set, it also starts a device authorization at Pyloros, sees it pending and revokes a token.
