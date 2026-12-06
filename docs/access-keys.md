# Access keys and app passwords

S3 clients and WebDAV clients cannot run an OAuth flow, so a user issues them a credential of their own: an **S3 access key** (a key ID and a secret access key, for SigV4) or a **WebDAV app password** (a key ID used as the Basic user name, and a password). A credential acts as the user who made it, with that user's roles and access; it never replaces the Pyloros account password, and the S3 and WebDAV endpoints accept nothing else. The spec is `access-keys` (phase 4a, decisions C2, C4, C5 and C16 of D-4a.6).

The code:

- `crates/application/src/usecases/access_keys/`: create, list and revoke.
- `crates/application/src/credentials/`: how the s3 and dav roles authenticate a credential. `authenticator.rs` holds the verifier, `cache.rs` the per-node cache, `revocation.rs` the cross-node eviction and `secrets.rs` the sealing and hashing.
- `crates/adapters/postgres/src/credentials.rs`: the `access_keys` table.
- `crates/adapters/auth-pyloros/src/roles.rs`: the role read.
- `crates/interfaces/http/src/routes/access_keys.rs`: the REST routes.

| Request | Who | Use |
| --- | --- | --- |
| `POST /v1/access-keys` | `rustdrive:write`, role admin or member | Create a credential. Answers **201** with it and its secret, the only time the secret is shown |
| `GET /v1/access-keys` | `rustdrive:read`, any member | The caller's own credentials, newest first, in pages (`pageSize`, `pageToken`), never with a secret |
| `DELETE /v1/access-keys/{id}` | `rustdrive:write`, the owner; or role admin with `rustdrive:admin` | Revoke a credential. Answers **204** |

## Creating

`POST /v1/access-keys` takes these fields:

- `kind`: `s3` or `webdav`.
- `label`: 1 to 100 characters, without control characters. It is required and shown in listings.
- `readOnly`: optional, default `false`.
- `rootId`: an optional folder. The credential then reaches only that folder's subtree.
- `expiresAt`: an optional time in the future. A credential past it is refused.

Validation:

- An empty label, or an `expiresAt` that has passed, is **400** `invalid_request`.
- A guest (`rustdrive:guest`) gets **403** `forbidden`, and nothing is created.

The scope root must be a folder the caller can read:

- A folder they cannot read, a node of another tenant, or an unknown ID answers **404** `not_found`. These cases look the same as for any unreadable node, so the answer does not reveal that the folder exists.
- A file, or a folder in the trash, is **400**.

Scopes only narrow access. Every request a credential makes still passes the ReBAC check for its owner, so a key rooted at a folder its owner may only read cannot write into it.

The response is `{"key": {...}, "secret": "..."}`.

The key ID is `RDK` followed by 17 base32 characters (`A-Z`, `2-7`), unique across the deployment:

- For an S3 key, it is the access key ID.
- For an app password, it is the Basic user name.

The secret is:

- For S3, 40 characters, used as the secret access key.
- For WebDAV, 32 base32 characters, used as the password.

It is not stored in a form that can be shown again; lose it and create another credential. Creating writes an `access_key.created` event with:

- the key ID, kind, owner and label;
- the read-only flag, the root and the expiry.

It never contains the secret.

## How the secret is stored

The `access_keys` table never holds a plaintext secret:

- **S3 secret.** SigV4 needs the secret itself to check a signature, so it is sealed with the tenant's KEK. The ciphertext is in `secret_sealed`, with `kek_version`, and the associated data binds it to the tenant, the KEK version and the key ID.
  - Rotating the tenant's KEK does not touch existing keys; they keep the version they were sealed with.
  - [Shredding](keys.md) the tenant's keys makes every S3 key of the tenant unusable. The secret no longer opens, and the request is refused as unauthenticated.
- **App password.** It is hashed with Argon2id, with the same parameters and concurrency gate as share-link passwords. Only the PHC string is in `password_hash`.

A database CHECK keeps exactly one of the two per row, matching its kind.

## Listing and revoking

`GET /v1/access-keys` lists the caller's own credentials, admins included. Each one has:

- `id`, `kind` and `label`;
- `readOnly`, `rootId` and `expiresAt`;
- `createdAt` and `lastUsedAt`.

`lastUsedAt` is written at most once a minute per credential, so it is never more than a minute older than the last successful request.

`DELETE /v1/access-keys/{id}` revokes a credential:

- The owner may revoke it, or a tenant admin whose token has the `rustdrive:admin` scope.
- Anyone else gets **404** `not_found`, like an unknown key ID, and the credential stays active.
- A malformed key ID is **400**.

Revoking deletes the row and writes an audited `access_key.revoked` event in the same transaction.

## Authenticating S3 and WebDAV requests

The s3 and dav roles authenticate the same way, each with its own authenticator (a node running both keeps two caches; a revocation evicts from both). For every request it:

1. **Finds the credential by key ID.** S3 and WebDAV requests name no tenant. An unknown, revoked or expired key is refused as unauthenticated:
   - S3 answers `InvalidAccessKeyId`.
   - WebDAV answers `401` with a Basic challenge.
2. **Checks the secret.**
   - S3: the role verifies the SigV4 signature with the unsealed secret, from the `Authorization` header or from the query string of a presigned URL. A presigned URL goes through these same steps on every use, so revoking or expiring its key, or the key's scope, applies to URLs already handed out; its `X-Amz-Expires` may not exceed seven days. Presigned URLs reach Rustdrive's S3 gateway, which decrypts as for any request, never RustFS directly.
   - WebDAV: the password is checked against its Argon2id hash.
3. **Reads the owner's product roles from Pyloros.** `GET /api/v1/users/{user_id}/roles` uses the service client of `authz.pyloros.{url, client_id, client_secret}`, which needs `roles:read`. Only the roles bound to the tenant's organization (`org_roles`) count. Global roles never authorize a credential, because the role read cannot tell which organization is the user's primary one, the only one a token applies them to. Grant product roles per organization; a user removed from the organization loses every credential in that tenant. Answers are cached for 60 s per user.
   - A user with no role left is refused as unauthenticated.
   - If Pyloros cannot be reached, or the service client is not configured, the answer is **503** `unavailable`. A credential never authenticates without its owner's roles.
4. **Builds the request's identity.** It is the owner's identity in their tenant:
   - The `rustdrive:write` scope is dropped for a read-only credential.
   - `rustdrive:admin` is never granted.
   - The scope root, if any, is carried to the protocol layer.

### The per-node cache

A verified credential is cached on the node for `access_keys.cache_seconds` (default 30), so a busy client does not pay a database read and, for WebDAV, an Argon2 hash on every request:

- An app password is cached under the SHA-256 of the presented password, never the password itself.
- Expiry is checked on every cache hit.

### Revocation across nodes

Revocation reaches every node at once. Each node follows the event bus the way the authorization cache does: when `access_key.revoked` commits, every node drops that tenant's cached credentials, and the key's next request finds no row. Two cases drop the whole cache:

- a wake-up the node could not read;
- the first wake-up after start.

`access_keys.cache_seconds` only bounds how long a lost eviction can last.

### Brute-force protection

Failed authentications are counted per key ID, and per client address when the protocol layer resolves one (through `api.trusted_proxies`), over the shared rate limiter. Until the S3 and WebDAV interfaces pass the client address, only the per-key counter applies:

- Each counter allows `access_keys.failed_auth_per_window` failures (default 10) per `access_keys.failed_auth_window_seconds` (default 300).
- A wrong app password counts, and so does each S3 `SignatureDoesNotMatch`.
- Once either counter is spent, the next attempt answers **429** (S3: `SlowDown`) before any secret is checked, until the window passes.
- A successful authentication does not reset the counters.

## Configuration

These are the `access_keys.*` settings in [operations](operations.md#configuration):

| Key | Default |
| --- | --- |
| `access_keys.cache_seconds` | `30` |
| `access_keys.failed_auth_per_window` | `10` |
| `access_keys.failed_auth_window_seconds` | `300` |

The role read also uses `authz.pyloros.url`, `authz.pyloros.client_id`, `authz.pyloros.client_secret` and `authz.pyloros.request_timeout_ms`.

## Example

The example:

1. A member creates a read-only S3 key and an app password.
2. The member lists them; no secret is shown.
3. The member revokes the S3 key.

`RUSTDRIVE_TOKEN` is a member's access token. `scripts/smoke/access-keys.sh` runs exactly this block against a server and checks that it prints the output below. The CI `smoke` job runs it on every pull request.

<!-- smoke:access-keys:begin -->
```bash
api="$RUSTDRIVE_URL/v1/access-keys"
auth="Authorization: Bearer $RUSTDRIVE_TOKEN"

# An S3 key: the secret is in this response only.
created=$(curl -fsS -H "$auth" -H "Content-Type: application/json" "$api" \
  -d '{"kind":"s3","label":"backup","readOnly":true,"expiresAt":"2999-01-01T00:00:00Z"}')
key=$(jq -r .key.id <<<"$created")
jq -r '"\(.key.kind) \(.key.label) readOnly=\(.key.readOnly) secret=\(.secret | length) chars"' \
  <<<"$created"
[[ $key =~ ^RDK[A-Z2-7]{17}$ ]] && echo "key ID ok"

# A WebDAV app password.
password=$(curl -fsS -H "$auth" -H "Content-Type: application/json" "$api" \
  -d '{"kind":"webdav","label":"laptop"}' | jq -r .secret)
echo "app password: ${#password} chars"

# The listing, newest first, never holds a secret.
curl -fsS -H "$auth" "$api" | jq -r '.keys[] | "\(.kind) \(.label) secret=\(has("secret"))"'

# Revoke the S3 key.
curl -fsS -o /dev/null -w '%{http_code}\n' -X DELETE -H "$auth" "$api/$key"
curl -fsS -H "$auth" "$api" | jq -r '.keys[].label'
```
<!-- smoke:access-keys:end -->

Output:

<!-- smoke:access-keys-output:begin -->
```text
s3 backup readOnly=true secret=40 chars
key ID ok
app password: 32 chars
webdav laptop secret=false
s3 backup secret=false
204
laptop
```
<!-- smoke:access-keys-output:end -->

To use the key, give its ID and secret to an S3 client as the access key ID and secret access key, at the s3 role's endpoint. To use the app password, give its key ID as the user name and the password to a WebDAV client, at the dav role's endpoint. The routes those roles serve are in the `s3-gateway` and `webdav` specs.
