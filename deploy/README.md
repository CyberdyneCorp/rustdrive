# Development stack

`deploy/compose.yaml` runs everything Rustdrive talks to: PostgreSQL, a 4-node RustFS cluster, Pyloros, Vault (dev mode), Kubo and ClamAV. The `web` profile adds a static server for the built web app. The compose project is named `rustdrive-dev`. Every port is bound to `127.0.0.1`, and every credential below is for local development only.

Requirements: Docker with Compose v2.20 or later, and about 2 GB of free RAM.

## Start, stop, reset

Run these from the repository root.

| Task | Command |
| --- | --- |
| Start (4-node RustFS) and wait until every service is healthy | `docker compose -f deploy/compose.yaml up -d --wait` |
| Start with a single RustFS node (laptops) | `docker compose -f deploy/compose.yaml --profile single up -d --wait` |
| Add MinIO for the blob-store conformance suite | `docker compose -f deploy/compose.yaml --profile cluster --profile conformance up -d --wait` |
| Add the web app on `http://127.0.0.1:28080` (see [Web app](#web-app)) | `docker compose -f deploy/compose.yaml --profile cluster --profile web up -d --wait` |
| Add IPFS Cluster and arlocal (phase 6) | `docker compose -f deploy/compose.yaml --profile cluster --profile ipfs-cluster --profile arweave up -d --wait` |
| Status | `docker compose -f deploy/compose.yaml ps -a` |
| Logs of one service | `docker compose -f deploy/compose.yaml logs -f pyloros` |
| Stop, keep data | `docker compose -f deploy/compose.yaml stop` |
| Remove containers, keep data | `docker compose -f deploy/compose.yaml --profile cluster --profile single --profile conformance --profile web --profile ipfs-cluster --profile arweave down` |
| Reset: remove containers and all data | `docker compose -f deploy/compose.yaml --profile cluster --profile single --profile conformance --profile web --profile ipfs-cluster --profile arweave down -v` |

A first start from a clean Docker state takes about 1–2 minutes plus image downloads.

For read-replica tests, `deploy/compose.replica.yaml` runs a separate PostgreSQL primary (`127.0.0.1:25442`) and a streaming replica two seconds behind (`127.0.0.1:25443`) as its own project, `rustdrive-replica`; see [docs/ops/scaling.md](../docs/ops/scaling.md#trying-it-locally).

For the tenant-move end-to-end test, `deploy/compose.shards.yaml` runs a catalog server (`127.0.0.1:25462`), two shard servers (`s0` on `127.0.0.1:25463`, `s1` on `127.0.0.1:25464`) and a RustFS node (`127.0.0.1:29300`) as its own project, `rustdrive-shards`; see [docs/ops/sharding/moves.md](../docs/ops/sharding/moves.md#end-to-end-test).

Profiles: `deploy/.env` sets `COMPOSE_PROFILES=cluster`, so the 4-node cluster starts by default. Any `--profile` flag replaces that default, which is why the MinIO command names `cluster` again. Do not switch between `cluster` and `single` without a reset: they publish the same ports.

Two one-shot containers run before Pyloros on every start and exit with status 0: `pyloros-keys` (creates Pyloros' RS256 signing keys and `MASTER_KEY` once, in the `pyloros-keys` volume) and `pyloros-migrate` (applies Pyloros' schema). `ps -a` shows them as `Exited (0)`; that is expected.

## Services

| Service | Host address | Credentials / notes |
| --- | --- | --- |
| PostgreSQL | `127.0.0.1:25432` | Rustdrive: user `rustdrive`, password `rustdrive`, database `rustdrive`. Pyloros has its own role and database (`pyloros` / `pyloros`), created on first start by `postgres/initdb/` |
| RustFS S3 API | `http://127.0.0.1:29000` | Access key `rustdrive`, secret `rustdrive-dev-secret`. Bucket `rustdrive` is created on start (`rustfs/buckets.json`), with public access blocked |
| RustFS console | `http://127.0.0.1:29001` | Same credentials |
| Pyloros | `http://127.0.0.1:28000` | Issuer `http://127.0.0.1:28000`. Health: `/api/v1/health`, `/api/v1/health/ready`. Discovery: `/.well-known/openid-configuration`. Bootstrap admin email: `admin@rustdrive.example.com` (Pyloros rejects reserved TLDs such as `.test`). CORS allows the web app origins `http://127.0.0.1:5173` and `http://127.0.0.1:28080` |
| Vault (dev mode, in-memory) | `http://127.0.0.1:28200` | Root token `rustdrive-dev-root`. Data is lost on every restart |
| Kubo RPC API | `http://127.0.0.1:25001` | No auth; never publish this port |
| Kubo gateway | `http://127.0.0.1:28081` | |
| ClamAV (clamd) | `127.0.0.1:23310` | Signatures are kept in the `clamav` volume |
| MinIO (profile `conformance`) | `http://127.0.0.1:29100` | Same credentials as RustFS. The conformance suite creates its own bucket |
| Web app (profile `web`) | `http://127.0.0.1:28080` | Caddy serving `web/build` with the strict CSP; see [web/README.md](web/README.md) |
| IPFS Cluster REST API (profile `ipfs-cluster`) | `http://127.0.0.1:29094` | One peer in front of `kubo` (`ipfs.mode = "cluster"`, `ipfs.cluster_url`); no auth, dev cluster secret; never publish this port |
| arlocal (profile `arweave`) | `http://127.0.0.1:21984` | Arweave gateway emulator for `arweave.mode = "direct"` (`arweave.gateway_url`). In memory: a restart starts an empty chain. `GET /mine` mines a block, `GET /mint/<address>/<winston>` funds a wallet |

The 4 RustFS nodes (`rustfs1`…`rustfs4`) each hold one drive (erasure coding 2+2). Only `rustfs1` is published on the host. Inside the compose network it is also reachable as `rustfs:9000` (an alias on `rustfs1`, or on `rustfs-single` with `--profile single`).

Every host port can be changed with an environment variable when you start the stack: `RUSTDRIVE_PG_PORT`, `RUSTDRIVE_S3_PORT`, `RUSTDRIVE_S3_CONSOLE_PORT`, `RUSTDRIVE_PYLOROS_PORT`, `RUSTDRIVE_VAULT_PORT`, `RUSTDRIVE_KUBO_API_PORT`, `RUSTDRIVE_KUBO_GATEWAY_PORT`, `RUSTDRIVE_CLUSTER_API_PORT`, `RUSTDRIVE_ARLOCAL_PORT`, `RUSTDRIVE_CLAMAV_PORT`, `RUSTDRIVE_MINIO_PORT`, `RUSTDRIVE_WEB_HOST_PORT`. Pyloros' issuer follows `RUSTDRIVE_PYLOROS_PORT`, so use the same port in `identity.issuer`. `RUSTDRIVE_PYLOROS_ADMINS` (comma-separated emails) and `RUSTDRIVE_PYLOROS_PROTECTED_RESOURCES` (Pyloros' `OAUTH_PROTECTED_RESOURCES` JSON) are passed through to Pyloros. `RUSTDRIVE_PYLOROS_CORS_ORIGINS` replaces Pyloros' `CORS_ALLOWED_ORIGINS` (default `http://127.0.0.1:5173,http://127.0.0.1:${RUSTDRIVE_WEB_HOST_PORT:-28080}`, so the default follows a moved web app); if you move the web app to another port, also register its callback with `setup.sh --web-redirect-uri`.

### Why the issuer is `127.0.0.1`

Pyloros puts its configured issuer into tokens and its discovery document, and Rustdrive's readiness probe requires the discovery document to name exactly the configured `identity.issuer`. The issuer is therefore the address the host uses, `http://127.0.0.1:28000`. Containers inside the compose network cannot reach Pyloros at that address; that is fine while Rustdrive runs on the host.

## Pinned images

`scripts/check_image_pins.py` fails on an image with no tag, `latest`, another floating tag, or a major-only tag without a digest. Run it after changing an image: `python3 scripts/check_image_pins.py` (needs PyYAML).

| Service | Image | Digest |
| --- | --- | --- |
| postgres | `postgres:17-alpine` | `sha256:f9cf3e1f0066f0eb0c48707d864f0ac5941e9ff454a072077d97a4d278d07d73` |
| rustfs1…4, rustfs-single | `rustfs/rustfs:1.0.7` | `sha256:69bd3c4d8d79b74723bfd68c9fbd9085155d4d4b44a5a136d87502f3075cc68c` |
| pyloros, pyloros-keys, pyloros-migrate | `ghcr.io/cyberdynecorp/pyloros:0.1.0` | tag only (see below) |
| vault | `hashicorp/vault:2.2.2` | `sha256:dfa48c2fa2b0099ccb47681ec5c4804bf5aec9d6879ecfee07ad4b92a5427ad6` |
| kubo | `ipfs/kubo:v0.43.2` | `sha256:31b965f24ee47e3cb3832a5e3973f5102dd643932a9621a8c2fd7dbe5a0a799b` |
| ipfs-cluster | `ipfs/ipfs-cluster:v1.1.6` | `sha256:a83266c524f1c0bc81d14fe3c8b46c5b83a7b2d8432fb8a50300f27d3c863dcd` |
| arlocal | `textury/arlocal:v1.1.66` | `sha256:eab6469c7a5fef7ea30a7eb302e1dc564c4fab5b790d42ee89cecc87005bae39` (amd64 only; runs emulated on Apple silicon) |
| clamav | `clamav/clamav:1.5.5-debian` | `sha256:5d5e5c417136d53eb326985c8cb7b39427e8cd70f1d8d1ab039622d80322e7cf` |
| minio | `pgsty/minio:RELEASE.2026-08-04T00-00-00Z` | `sha256:b6bfe7239bfc83fb90d31612d9704d86039dd714f7904b3f1ad68f211e602372` |
| web | `caddy:2.11.9-alpine` | `sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0` |

The Pyloros image is pinned by tag only. The Pyloros repository and its ghcr image are private, so build the image locally before the first `up`. This needs GitHub access to `CyberdyneCorp/pyloros`. The script checks out the pinned commit of tag `v0.1.0` (`7b0b5ffa29352d2f4fa98391933fec0d6a111006`) and refuses to build if the tag has moved:

```sh
deploy/pyloros/build-image.sh
```

## Run Rustdrive against the stack

Configuration keys and the `RUSTDRIVE_<SECTION>__<KEY>` naming are described in [docs/operations.md](../docs/operations.md). `blob.allow_http` is needed because the dev RustFS speaks plain HTTP; never set it in production.

```sh
export RUSTDRIVE_DATABASE__URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive
export RUSTDRIVE_BLOB__ENDPOINT=http://127.0.0.1:29000
export RUSTDRIVE_BLOB__ALLOW_HTTP=true
export RUSTDRIVE_BLOB__ACCESS_KEY_ID=rustdrive
export RUSTDRIVE_BLOB__SECRET_ACCESS_KEY=rustdrive-dev-secret
export RUSTDRIVE_IDENTITY__ISSUER=http://127.0.0.1:28000
export RUSTDRIVE_API__LISTEN=127.0.0.1:8080
export RUSTDRIVE_LOG__FORMAT=pretty   # optional; json is the default

cargo run -p rustdrive -- migrate
cargo run -p rustdrive -- serve --role api,worker
```

In another terminal:

```sh
curl -i http://127.0.0.1:8080/readyz
# HTTP/1.1 200 OK
# {"status":"ready","checks":{"blob_store":"ok","database":"ok","identity_provider":"ok"}}
```

A `503` names the failing dependency in `"failing"`; the reason is in the Rustdrive log. Common causes: the stack is not healthy yet (`docker compose -f deploy/compose.yaml ps`), `migrate` was not run, or `identity.issuer` does not match Pyloros' issuer exactly (including the port).

## Web app

The `web` profile serves the built SvelteKit app with Caddy and the Content-Security-Policy from `deploy/web/Caddyfile`. Build the app first and export the web client ID that `setup.sh` wrote; the start fails if `web/build` does not exist.

```sh
(cd web && npm ci && npm run build)
set -a; . deploy/.env.local; set +a
docker compose -f deploy/compose.yaml --profile cluster --profile web up -d --wait
curl -s http://127.0.0.1:28080/config.json
```

The container reads `RUSTDRIVE_PYLOROS_WEB_CLIENT_ID` (its healthcheck fails while it is empty, so a missing export makes `up --wait` fail instead of serving an unusable login) and `RUSTDRIVE_API_URL` (default `http://127.0.0.1:8080`) from your shell; the issuer follows `RUSTDRIVE_PYLOROS_PORT`. After rebuilding `web/build`, restart the server (`docker compose -f deploy/compose.yaml restart web`): the build replaces the directory, and Caddy reads the CSP script hash at start. The paths, headers and variables are described in [web/README.md](web/README.md).

## Pyloros setup and login

<!-- Owned by the Pyloros setup task (4.3 / 4.4): setup.sh, seeded users and the login helper. -->

Scripts in `deploy/pyloros/` register Rustdrive in Pyloros and seed a dev tenant. They need Python 3.9+ (standard library only) and the `cyberauth` CLI from the Pyloros `v0.1.0` source, on `PATH` or named by `CYBERAUTH`:

```sh
cargo install --path <pyloros checkout>/cli --locked   # installs cyberauth
```

The scripts sign in through a throwaway cyberauth profile directory, so your own cyberauth profiles and keychain are never touched. Every script is idempotent: a second run prints `no changes`.

### First time on a fresh stack

```sh
deploy/pyloros/seed-dev.sh
```

It runs three steps:

1. **Registers the Pyloros operator** `admin@rustdrive.example.com` through Pyloros' public sign-up. Pyloros makes it an administrator because the address is in `ADMIN_EMAIL_LIST` (`RUSTDRIVE_PYLOROS_ADMINS`).
2. **Runs `setup.sh`**, which registers Rustdrive in Pyloros (see the next section).
3. **Seeds the dev tenant**: organization `rustdrive-dev`, plus users `member@rustdrive.example.com` and `guest@rustdrive.example.com`. All three users get the organization as their primary one, and each gets one role bound to it: `admin`, `member` or `guest`.

Generated passwords are printed once and kept in `deploy/.env.local`.

`seed-dev.sh` refuses a Pyloros that is not on loopback. Seeded users exist only in the dev stack. The email domain is `example.com` because Pyloros rejects reserved TLDs such as `.test`.

### What `setup.sh` registers

`deploy/pyloros/setup.sh` works against any Pyloros. It signs in as an administrator, using `PYLOROS_ADMIN_EMAIL` and `PYLOROS_ADMIN_PASSWORD_FILE`, or the operator stored in the env file. If that account is not an administrator, the script stops before changing anything and says which permission is missing. Otherwise it reads each object first, creates it if missing and corrects it if it differs.

| Object | Value |
| --- | --- |
| Scopes | `rustdrive:read`, `rustdrive:write`, `rustdrive:share`, `rustdrive:admin`, `rebac:manage`, `rebac:check`, `rebac:read` (`roles:read` is built in) |
| Protected resources | `https://rustdrive.localhost/api` (audience `rustdrive-api`) and `https://rustdrive.localhost/mcp` (audience `rustdrive-mcp`), both with the four `rustdrive:*` scopes. Pyloros only accepts `https` resource URIs; change the base with `--public-url` |
| `rustdrive-web` | Public client, trusted (no consent screen), `authorization_code` + `refresh_token` with PKCE. Redirects `http://127.0.0.1:5173/auth/callback` (dev server) and `http://127.0.0.1:28080/auth/callback` (`web` profile); `--web-redirect-uri` (repeatable) replaces both. Post-logout redirect `<origin>/signed-out` for the origin of each redirect URI. Access-token audience `rustdrive-api` |
| `rustdrive-cli` | Public client, device grant (RFC 8628) + `refresh_token`. Access-token audience `rustdrive-api` |
| `rustdrive-service` | Confidential client, `client_credentials`, scopes `rebac:manage rebac:check rebac:read roles:read`. Access-token audience `rustdrive-api` |
| Role catalog | Roles `admin`, `member`, `guest` on `rustdrive-service`, with the product permissions each grants ([docs/pyloros.md](../docs/pyloros.md#setup)) |
| ReBAC model | `deploy/pyloros/rebac-model.json`, installed on `rustdrive-service`; `setup.sh --check` reports drift ([docs/pyloros.md](../docs/pyloros.md)) |

Pyloros prefixes role keys with the client ID of the client that defines them, and a role key may not contain `:`. Tokens therefore carry `<service client id>:member`, for example `cyb_VsHSEjf0bq-URZxe:member`, not `rustdrive:member`. Because the web and CLI clients share the `rustdrive-api` audience with `rustdrive-service`, their user tokens include that catalog.

### The env file

`deploy/.env.local` is git-ignored and mode 0600. It holds:

- `RUSTDRIVE_IDENTITY__ISSUER`
- `RUSTDRIVE_PYLOROS_URL`, `RUSTDRIVE_PYLOROS_AUDIENCE`
- `RUSTDRIVE_PYLOROS_{WEB,CLI,SERVICE}_CLIENT_ID`, `RUSTDRIVE_PYLOROS_WEB_REDIRECT_URI`
- `RUSTDRIVE_PYLOROS_SERVICE_CLIENT_SECRET`, the only copy of the service secret
- `RUSTDRIVE_DEV_ORG_ID`
- `RUSTDRIVE_DEV_{ADMIN,MEMBER,GUEST}_{EMAIL,PASSWORD}`

Keys without `__` are not Rustdrive settings, so `set -a; . deploy/.env.local; set +a` is safe before `cargo run`.

A rerun never rotates the service secret. If the client exists but the env file lost its secret, `setup.sh --rotate-service-secret` issues a new one (zero grace period).

After a reset (`down -v`), delete `deploy/.env.local` and run `seed-dev.sh` again.

### Get a token

```sh
deploy/pyloros/login.sh member            # prints the access token
deploy/pyloros/login.sh guest --claims    # prints the decoded claims instead
curl -H "Authorization: Bearer $(deploy/pyloros/login.sh admin)" http://127.0.0.1:8080/...
deploy/pyloros/login.sh admin --admin-scope   # also asks for rustdrive:admin (admin endpoints)
```

Pyloros has no password grant, so the helper does what a browser would, without one:

1. Password sign-in at `/api/v1/auth/login`, which returns a session cookie.
2. Authorization code with PKCE for the trusted `rustdrive-web` client.
3. Code exchange at the token endpoint.

The resulting token has:

- `aud`: `rustdrive-api`
- `org` and `orgs`: the `rustdrive-dev` organization
- `org_roles`: `{"<org id>": ["<service client id>:<role>"]}`
- `org_permissions`: `{"<org id>": [...]}`, the role's product permissions (empty for `guest`)

`roles` and `permissions` are empty. Pyloros allows 10 sign-ins per minute per address by default, and the helper reports a `429` as such.

### Test

```sh
python3 deploy/pyloros/test_setup.py
```

It takes about 20 s and leaves nothing behind. The test starts its own compose project, `rd-pyloros-test`, with only Postgres and Pyloros on ports 35433 and 38001. `compose.test.yaml` raises the login rate limit for it. The test then:

- runs `seed-dev.sh` on the empty tenant;
- asserts that a second `setup.sh` run reports no changes and keeps the env file and secret byte for byte;
- checks the role catalog's product permissions, and that `setup.sh --check` fails after the installed model or the model file was edited (see [docs/pyloros.md](../docs/pyloros.md#tests));
- checks that a non-admin run fails without changing anything;
- checks the web client's callback and post-logout redirect URIs for both web origins;
- sends a CORS preflight to the token endpoint from both web origins (allowed) and from another one (refused);
- checks that the default CORS origins follow `RUSTDRIVE_WEB_HOST_PORT` (from `docker compose config`, before the stack starts);
- decodes each seeded user's token and checks its audience, role and `org_permissions`.

Finally it removes the project with `down -v`.

## Decentralized storage (phase 6)

The `ipfs-cluster` and `arweave` profiles add IPFS Cluster (in front of the `kubo` service) and arlocal. CI (`.github/workflows/decentral.yml`) runs the same Kubo and Cluster images, the Kubo CLI `v0.43.2` (`kubo_v0.43.2_linux-amd64.tar.gz`, SHA-256 `94b3199660350530438be8bebf51e1e995d0bfae57184294c2f35b9a128378ca`) and arlocal `1.1.66` installed with `npm ci` from `tests/arweave/package-lock.json`. Tests named `ipfs_kubo_*` and `arlocal_*` run against them when these variables are set:

```sh
export RUSTDRIVE_KUBO_URL=http://127.0.0.1:25001
export RUSTDRIVE_CLUSTER_URL=http://127.0.0.1:29094
export RUSTDRIVE_ARLOCAL_URL=http://127.0.0.1:21984
```

The Kubo node keeps the private `test` profile: dev content is never announced. arlocal listens on loopback over plain HTTP, so a node using it needs `egress.allow_private_targets` and `egress.allow_http` (development only).
