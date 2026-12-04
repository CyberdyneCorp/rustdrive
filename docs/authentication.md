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

**Pending:** the permission column is not enforced yet. The extractor supports it, but the route handlers still declare only the scope (`RequireScope<Write>` on `POST /v1/drives`, `RequireScope<Admin>` on the admin routes), so today a member or guest whose token carries `rustdrive:admin` passes authentication on the admin endpoints. Each route owner switches its handlers to the permission form (see the handoff in `openspec/changes/phase-1-core-drive/streams.md`, section 5). The ignored test `permission_denials_by_endpoint_table` in `crates/interfaces/http/tests/auth.rs` checks the denials and is to be enabled once every route has switched.

## Tests

- `cargo test -p rustdrive-auth-pyloros` runs the verifier against a local fake issuer with generated keys: valid, expired, not yet valid, wrong audience or issuer, bad signature, `alg` confusion, rotated key, throttled unknown-kid refreshes, JWKS outage (failing and hanging), a moved JWKS, introspection, and the discovery and introspection back-off.
- `crates/interfaces/http/tests/auth.rs` covers tenant selection (primary, second and non-member organization), absent role claims, the role × endpoint table and the scope × endpoint table. The permission denials of that table are an ignored test until the routes adopt their permissions (see above).
- Against a running Pyloros (skipped unless set): `RUSTDRIVE_TEST_PYLOROS_ISSUER=http://127.0.0.1:28000` checks that the live JWKS is fetched and a forged token is rejected. Add `RUSTDRIVE_TEST_PYLOROS_TOKEN=$(deploy/pyloros/login.sh member)` and `RUSTDRIVE_TEST_PYLOROS_ROLES_CLIENT_ID` (the service client ID) to verify a real token and its role. `RUSTDRIVE_TEST_PYLOROS_AUDIENCE` overrides the audience (default `rustdrive-api`).
