# Pyloros setup and the ReBAC model

Rustdrive keeps everything it needs from Pyloros in the repository, so every environment is set up the same way:

| File | What it is |
| --- | --- |
| `deploy/pyloros/setup.sh` (`setup.py`) | Registers scopes, protected resources, the three clients, the role catalog with its product permissions, and installs the ReBAC model. Idempotent; `--check` only compares the installed model |
| `deploy/pyloros/rebac-model.json` | The ReBAC model (design D-2.2), installed on the `rustdrive-service` client |
| `deploy/pyloros/rebac.py` | The model endpoints of Pyloros' `openapi/rebac.yaml`, a client-credentials token, and the model digest |
| `deploy/pyloros/consent-ui.json` | The consent page Pyloros shows before a self-registered MCP client gets a code ([The MCP resource](#the-mcp-resource)) |
| `deploy/pyloros/seed-dev.sh` | Dev stack only: registers the operator, runs `setup.sh`, seeds the `rustdrive-dev` organization and three users |
| `tests/pyloros/test_offline.py` | Checks of the model file and the role catalog that need no Pyloros |
| `tests/pyloros/test_rebac_model.py` | Contract test of the model against a running Pyloros |
| `tests/pyloros/test_mcp_resource.py` | Contract test of the `/mcp` resource, dynamic client registration and the role claims of an MCP token |
| `deploy/pyloros/test_setup.py` | End-to-end test of the scripts on a throwaway compose project |

The scripts need Python 3.9+ (standard library only) and, except for `--check`, the `cyberauth` CLI built from the pinned Pyloros checkout ([deploy/README.md](../deploy/README.md#pyloros-setup-and-login) explains how to install it, how to seed the dev stack, and the env file).

## Setup

On a fresh dev stack, `deploy/pyloros/seed-dev.sh` does everything. Against any other Pyloros, or after changing the model or the role catalog, run the setup script with an administrator's credentials (`PYLOROS_ADMIN_EMAIL` and `PYLOROS_ADMIN_PASSWORD_FILE`, or the operator in the env file):

```sh
deploy/pyloros/setup.sh
```

An administrator with an authenticator app is asked for a code; without a terminal, pass it in `PYLOROS_ADMIN_OTP`. Never turn MFA off for this.

On top of the phase-1 objects, it ensures:

| Object | Value |
| --- | --- |
| Permission catalog of `rustdrive-service` | exactly `drive.create_shared`, `drive.admin.audit`, `drive.admin.keys`, `drive.admin.jobs`, `drive.admin.groups`, `drive.admin.metadata_schemas`, `drive.admin.quotas`, `drive.admin.retention`, `drive.admin.legal_hold`, `drive.admin.ai` (`PRODUCT_PERMISSIONS` in `setup.py`) and the install permission `drive.operator.read` (`INSTALL_PERMISSIONS`) |
| Role `admin` | every product permission, never an install permission |
| Product `rustdrive` | registered and active (`PRODUCT` in `setup.py`): the product whose organization entitlements name a tenant's plan ([quotas](quotas.md)) |
| Role `member` | `drive.create_shared` |
| Role `guest` | none |
| Role `operator` | `drive.operator.read` ([below](#the-operator-permission)) |
| ReBAC model of `rustdrive-service` | `deploy/pyloros/rebac-model.json` |

The catalog follows the table: setup deletes a key the table no longer lists (Pyloros drops it from every role), and deletes and recreates a key whose description changed, because Pyloros cannot update one. The role grants are set right after, so a recreated key is granted again in the same run.

Pyloros puts a role's permissions in user tokens as `org_permissions: {"<org id>": [...]}`; Rustdrive reads them as described in [authz.md](authz.md#product-permissions). Check a seeded user's token with:

```sh
deploy/pyloros/login.sh member --claims
```

The model step signs in as `rustdrive-service` (client credentials, scopes `rebac:manage rebac:read`), reads the installed model and compares digests. It installs the repo copy (`PUT /api/v1/clients/me/rebac/model`) only when they differ, so a second run prints `ok: ReBAC model sha256:...` and `setup: no changes`. The digest is the SHA-256 of the model in canonical form: keys sorted, and each relation's destinations sorted and deduplicated, because Pyloros stores them as a set. The order of proofs inside a permission counts.

### Check for drift

```sh
deploy/pyloros/setup.sh --check
```

It changes nothing, needs only the service client's id and secret from the env file (no administrator, no `cyberauth`), and exits 1 when no model is installed or the installed one differs from `rebac-model.json` (or from `--model-file PATH`). CI runs it after setup; run it in every environment after a deploy.

## The model

```text
group          relations  member: user
               member   = member
drive          relations  organizer, member: user; member_group: group; org: organization
               manage = write = comment = organizer
               read     = organizer | member | member_group.member | org.member
folder, file   relations  parent: drive | folder; owner, editor, commenter, viewer: user;
                          editor_group, viewer_group: group; viewer_org: organization
               manage   = owner | parent.manage
               write    = owner | editor | editor_group.member | parent.write
               comment  = owner | editor | commenter | editor_group.member | parent.comment
               read     = owner | editor | commenter | viewer | editor_group.member
                          | viewer_group.member | viewer_org.member | parent.read
```

The exact definition is the JSON file; [architecture.md](architecture.md#rebac-model-per-file-and-folder) explains the choices. Two Pyloros rules shape it:

- Every object type a `via` relation can point to must declare the inherited permission. `parent` points to `folder` or `drive`, so `drive` declares all four permissions even though its members only get `read`. A model whose `drive` lacks `write` is refused with 422.
- A check stops after 16 hops or 1,024 work units and answers 503, never a denial. Pyloros resolves organization membership on the object that names the organization, while a group is one more object. The longest path is therefore file → 14 folders → drive → group (16 hops), which is why folders nest at most 14 levels below a drive root (`drive.max_depth`). Through an organization the same file takes 15 hops, so the organization path reaches the limit one folder deeper (15 folders allowed, 16 answer 503). The contract test pins both boundaries.

## Changing the model

The installed model is part of the API contract between Rustdrive and Pyloros. Change it like this:

1. Open an OpenSpec change that describes the new relation or permission and, for anything that removes or renames one, a migration note for existing relationships or for the code that checks the permission.
2. Edit `deploy/pyloros/rebac-model.json`, and the in-memory evaluator's copy of the rules in `crates/application` if it has one, in the same pull request.
3. Run the offline checks and the contract test (next section). Add a case to `tests/pyloros/test_rebac_model.py` for the new behavior.
4. Order the rollout by the kind of change:
   - **Additions** (a new relation, type or proof): install the model first with `deploy/pyloros/setup.sh`, then deploy the code that writes the new relationships. Pyloros accepts the new model while existing relationships stay valid.
   - **Removing or renaming a relation, or a relation's destination type**: deploy code that no longer writes or reads the old relation, delete its relationships (a batch job or a one-off script through the relationship API, at most 100 operations per batch), then run `deploy/pyloros/setup.sh`. Pyloros refuses a model under which a stored relationship's relation or subject type is no longer declared with 409, and setup stops with an error that points here; nothing is changed.
   - **Removing or renaming a permission**: Pyloros does not guard this. Permissions are not stored, so a model without the old name installs with 204 as long as its paths are valid, and every check of the old name from a running service is answered at once with 422 "Unknown object type or permission". For a rename (say `comment` to `annotate`): add the new permission next to the old one and install that model, deploy the code that checks only the new name, then remove the old permission and install again. For a removal, deploy code that no longer checks it first, then install the model.

   The 409 guard covers only relations and their destination types. Nothing in Pyloros stops a model change that drops a permission still in use.
5. Run `deploy/pyloros/setup.sh --check` in each environment.

Never edit the installed model by hand: `--check` fails until `setup.sh` reinstalls the repo copy.

## Tests

```sh
python3 -m unittest discover -s tests/pyloros -p 'test_offline.py'
python3 tests/pyloros/test_rebac_model.py
python3 tests/pyloros/test_mcp_resource.py
RUSTDRIVE_TEST_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive \
  python3 tests/pyloros/authz_matrix.py
python3 deploy/pyloros/test_setup.py
```

The live scripts read `deploy/.env.local` and need `cyberauth`, like `seed-dev.sh`. Arguments after `--` go to the test binary (`--nocapture`, a test name).

- `test_offline.py` (no Pyloros): the model's four types; `drive`, `folder` and `file` declare all four permissions; drive members, groups and organizations get only `read`; every destination is declared; every inherited path satisfies Pyloros' rule, and removing `drive.write` breaks it; the digest ignores key and destination order but not proof order; the role catalog table; setup adds missing catalog keys, deletes unknown ones and recreates one whose description changed; a token request that fails (unreachable Pyloros, no `access_token`) is a one-line setup error; arguments after `--` of the live scripts reach the test binary; the consent bundle describes every product scope and posts the ticket with `approve` or `deny`, and `deploy/compose.yaml` enables registration and mounts the bundle; `--cli-admin-scope off` drops `rustdrive:admin` from `rustdrive-cli` alone; only the operator table's operator holds the `operator` role in the operator organization.
- `test_rebac_model.py` (task 1.1) runs against the Pyloros in the env file (`--env-file`, `--pyloros-url`) with the operator's credentials. It registers its own confidential client, organization and two users with a random suffix, so it never touches the dev tenant or `rustdrive-service`, and deletes them at the end (Pyloros keeps a deleted client as inactive; `--keep` leaves them active). It checks that the variant without `drive.write` is refused with 422 and installs nothing; the model installs, reads back with the repo digest and reinstalls; organizer → drive → folder → file yields `manage`; a drive group's member reads but cannot write; a file 14 folders deep is readable through organization membership and through a drive group (16 hops), and an outsider gets an explicit denial there; through an organization 15 folders are allowed and 16 answer 503; through a group 15 folders answer 503.
- `test_mcp_resource.py` (phase 4b task 2.7); see [The MCP resource](#the-mcp-resource). `test_offline.py` checks its assertions: a token without the organization in `org` or `orgs`, or with the role in another organization, fails them, and so does an authorize refusal other than the missing PKCE challenge.
- `rebac_contract.py` (tasks 2.3, 2.4) runs the ReBAC adapter contract suite against the Pyloros in the env file; see [The ReBAC adapter](#the-rebac-adapter).
- `authz_matrix.py` (tasks 3.1, 3.7, phase-3 6.6) creates six users (the matrix's node roles), runs the authorization matrix (`cargo test -p rustdrive-http --test authz_matrix`), the listing budget (`cargo test -p rustdrive --test listing_perf`) and the search budget on 10,000 nodes (`cargo test -p rustdrive --test search_perf`; both perf tests also need `RUSTDRIVE_TEST_DATABASE_URL`) against the `rustdrive-service` client with `RUSTDRIVE_TEST_PYLOROS_{URL,CLIENT_ID,CLIENT_SECRET}`, `RUSTDRIVE_TEST_MATRIX_USERS` and `RUSTDRIVE_REQUIRE_PYLOROS=1`, and deletes the users (`--keep` leaves them). Every test deletes the relationships it wrote. It also builds the operator table's callers ([The operator permission](#the-operator-permission)): two organizations, six accounts with their roles, and a token for each through `rustdrive-web` (`RUSTDRIVE_TEST_PYLOROS_{ISSUER,AUDIENCE}`, `RUSTDRIVE_TEST_OPERATOR_ORG`, `RUSTDRIVE_TEST_OPERATOR_TOKENS`); it prints each token's `org_permissions`, never a token. `-- operator` runs the operator table alone. See [authz.md](authz.md#authorization-matrix).
- `test_setup.py` (tasks 1.2 and 1.3) starts its own compose project. Besides the phase-1 checks, it asserts the permission catalog and each role's permissions, that setup deletes an unknown catalog key and recreates one whose description changed (granting it again), each seeded user's `org_permissions`, the `operator` role's grant of `drive.operator.read`, that `--check` passes after setup, fails after the installed model was replaced by hand and passes again after `setup.sh` reinstalled it, and fails for an edited model file that was not installed.

## The operator permission

The operator API (`/v1/operator/*`, [ops/operator-api.md](ops/operator-api.md)) needs the install permission `drive.operator.read` in the operator organization, plus the `rustdrive:admin` scope. Setup defines the permission on `rustdrive-service` and a role `operator` that grants only it. Rustdrive counts the permission only in `operator.org_id`, so granting the `operator` role in a tenant's organization gives nothing. To make someone an operator:

1. Pick or create the operator organization in Pyloros: the installation owner's staff, not a customer. Set `operator.enabled = true` and `operator.org_id` to its ID on the api role.
2. Add the person to that organization and grant them the `operator` role of `rustdrive-service` there:

   ```sh
   cyberauth users orgs add <user id> --org <operator org id>
   cyberauth users roles grant <user id> --client <rustdrive-service id> --role operator --org <operator org id>
   ```

   The operator organization need not be their primary one.
3. They sign in asking for `rustdrive:admin` (`rustdrive login --admin`). Their token then carries the bare permission name under that organization, next to their other organizations' permissions: `org_permissions: {"<operator org>": ["drive.operator.read"], "<their tenant>": [...]}`.

Removing the role, or the person from the organization, ends their access when their current token expires.

`authz_matrix.py` checks this on live Pyloros (task A.9): it creates a tenant organization and an operator organization, grants the `operator` role to one account in the operator organization (its primary organization is the tenant) and to a tenant admin in their own organization, and runs the operator table on their real tokens. The tenant admin's token does carry `drive.operator.read`, under their own organization; Rustdrive ignores it there, so only the operator gets 200.

### Who can get `rustdrive:admin`

The scope alone grants nothing: every `/v1/admin/*` route also needs a product permission, and every operator route needs `drive.operator.read`. But Pyloros does not decide a scope by the user's roles: a client gets any scope in its `allowed_scopes` that it asks for, for any user who signs in. Observed on the compose Pyloros (`pyloros:0.1.0`, 2026-12-12):

- `rustdrive-web` (trusted, no consent screen) issued tokens carrying `rustdrive:admin` to the seeded member and to the seeded guest (`deploy/pyloros/login.sh member --admin-scope --claims`).
- `rustdrive-cli` accepted a device authorization request for `rustdrive:admin` from an unauthenticated device (200): the request is checked only against the client's allowed scopes. The flow could not be completed on that deployment, whose device verification page answered 503 ("Device verification unavailable"), so the token was not observed. Pyloros' device grant issues the scopes of the approved request (the same token path as the authorization code), so a member who approves gets the scope; `rustdrive-cli` is not trusted, so Pyloros shows the scope on the approval page first.

So every user of the two clients can hold `rustdrive:admin`, and a token without it gets 403 `insufficient_scope` on every admin and operator route; the permissions decide who succeeds. A separate admin-only client would not change this: a public client's ID is not a secret.

Pyloros offers one restriction, per client. `setup.sh --cli-admin-scope off` keeps `rustdrive:admin` off `rustdrive-cli`, and records the choice (`RUSTDRIVE_PYLOROS_CLI_ADMIN_SCOPE` in the env file) so later runs keep it; `--cli-admin-scope on` restores it. Then nobody gets the scope through the CLI or the console TUI: tenant admins administer through the web app's admin screens, and the operator console cannot be used, because the operator API is reachable only with the scope. `rustdrive-web` keeps the scope either way, since its admin screens need it.

## The MCP resource

The MCP server (`--role mcp`, phase 4b) accepts only access tokens issued for the `/mcp` protected resource. `setup.py` registers it next to `/api`: `<public URL>/mcp` with audience `rustdrive-mcp` and the four product scopes (`rustdrive:read`, `rustdrive:write`, `rustdrive:share`, `rustdrive:admin`). MCP clients are not registered by setup: each one registers itself with Pyloros, which needs two settings on the Pyloros service (both in `deploy/compose.yaml`; set them in every deployment that serves MCP):

| Setting | Why |
| --- | --- |
| `OAUTH_DCR_ENABLED=true` | Turns on dynamic client registration at `POST /api/v1/auth/oauth2/register` and advertises it as `registration_endpoint` in discovery. Pyloros registers only public clients (`token_endpoint_auth_method` `none`, PKCE) with the `authorization_code` and `refresh_token` grants, and only loopback `http` redirect URIs or `https` origins listed in `OAUTH_DCR_ALLOWED_REDIRECT_ORIGINS`. It allows 10 registrations per address and hour (`RATELIMIT_DCR_PER_HOUR`) |
| `PYLOROS_CONSENT_UI_PATH` | A self-registered client is never trusted, so the user approves it once on a consent page. Pyloros renders it from this bundle (`deploy/pyloros/consent-ui.json`, mounted at `/etc/pyloros/consent-ui.json`); without it, authorization answers 503 "Interactive consent unavailable". The bundle is a MiniJinja `template` that posts the signed `ticket` and a `decision` of `approve` or `deny`, and `descriptions` for the scopes it lists |

A dev stack started before these settings existed needs its Pyloros container recreated once (`docker compose -f deploy/compose.yaml up -d pyloros`); the database and its clients stay.

The flow an MCP client runs: register (`client_name`, `redirect_uris`, `scope`), send the user to `/api/v1/auth/oauth2/authorize` with an S256 PKCE challenge and `resource=<public URL>/mcp`, and exchange the code with the verifier (and the same `resource`). The token has `aud` `rustdrive-mcp`, the client's `dcr_...` id in `client_id`, and the granted scopes. A registered client is offered every product scope; what the user may do is still decided by their roles and the ReBAC graph.

**Role claims.** The token carries the user's organizations and roles exactly like an `/api` token: `org` names the primary organization and `orgs` lists the memberships (what selecting the organization, with or without `X-Rustdrive-Tenant`, reads), and `org_roles` holds `<rustdrive-service id>:<role>` for each organization, so Rustdrive's claims mapper finds the role and never answers `role_claims_missing` for a healthy MCP token. A refreshed token carries them too. `org_permissions` is empty (`{}`): Pyloros fills it from the calling client's role permissions and those of admin-registered clients whose access-token audience is the token's audience, and no admin client has the audience `rustdrive-mcp`. Rustdrive does not depend on it, because a role's product permissions come from its static role table (decision A4), which grants the same permissions as `ROLE_PERMISSIONS` in `setup.py` except `drive.admin.legal_hold`, which counts only when the token carries it ([authz.md](authz.md#separating-legal-holds-from-administration)): an MCP token never places or lifts a hold. As a consequence, a permission granted in Pyloros outside that static role table (an extra role permission) applies to `/api` tokens only, never to MCP tokens.

`tests/pyloros/test_mcp_resource.py` proves all of this on the Pyloros in the env file:

```sh
python3 tests/pyloros/test_mcp_resource.py                # as the seeded member
python3 tests/pyloros/test_mcp_resource.py --user guest   # or admin
```

It checks that exactly one resource has the audience `rustdrive-mcp`, ends in `/mcp`, is active and offers exactly the four product scopes; that discovery advertises registration and a client registers itself as public and is offered the product scopes; that authorize without a PKCE challenge is refused with `invalid_request` naming the missing `code_challenge`; that a new client gets the consent page naming the `/mcp` resource and approving it yields a code on the loopback redirect URI; that the code and its verifier buy a token with `aud` `rustdrive-mcp`, the client's id, the product scopes, the dev organization as `org` and in `orgs`, and the user's role there in `org_roles`; that a refresh keeps all of that; that a replayed code is refused and ends the session it started (the rotated refresh token stops working); and that a wrong verifier is refused. It prints `org_permissions` without asserting it. It registers one client and deletes it at the end, also when a check fails (`--keep` leaves it); a failed delete fails the run. Mind the registration quota when rerunning it.

## The ReBAC adapter

`PylorosRebac` (`crates/adapters/auth-pyloros/src/rebac/`) implements the `RebacPort` over the endpoints of Pyloros' `openapi/rebac.yaml` at v0.1.0 and nothing else:

| Port call | Endpoint (under `/api/v1/clients/me/rebac`) | Refused before sending |
| --- | --- | --- |
| `check` | `POST /check` | a user id that is not a UUID |
| `check_bulk` | `POST /check/bulk` | more than 100 items |
| `lookup_resources` | `POST /lookup-resources` | a page outside 1 to 1,000 |
| `write` | `POST /relationships/batch` | more than 100 operations |

It authenticates as `authz.pyloros.client_id` with client credentials (`rebac:check rebac:read rebac:manage`) at `/api/v1/auth/oauth2/token`, reuses the token until 90% of its lifetime has passed, and fetches a new one once after a 401. A timeout (`authz.pyloros.request_timeout_ms`, `write_timeout_ms` for writes; each bounds the whole call, token refresh and reading the answer included), a connection error, a 429 or any 5xx, including the 503 of a check past the hop or work limit, is `Unavailable` (503 `unavailable`). A bulk item Pyloros could not decide is `Undetermined`, also a 503. Neither is ever a denial or an allow. Other refusals (400, 403, 409 when no model is installed, 422 with Pyloros' reason and the offending operation) are `Rejected`, an internal error: they mean a bug or a configuration mismatch. A write that times out may still be committed by Pyloros afterwards, so its outcome is unknown: whoever compensates it must not assume it was not applied. `lookup_resources` labels every id with the lookup's tenant, but the service client's graph spans tenants, so callers re-scope the ids against Postgres.

The contract suite (`crates/application/src/rebac_contract.rs`) is one list of cases run on the in-memory evaluator by `cargo test` everywhere, and on this adapter by `tests/pyloros/rebac_contract.py`:

```sh
python3 tests/pyloros/rebac_contract.py            # against the dev stack in deploy/.env.local
python3 tests/pyloros/rebac_contract.py -- --nocapture
# Task 2.5 on the same accounts: two `rustdrive serve` nodes on one database, a revocation on
# the first refused by the second within 2 s (fails without the database and S3 endpoint; the
# test users' personal-drive tuples stay in the graph)
RUSTDRIVE_TEST_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive \
RUSTDRIVE_CONFORMANCE_ENDPOINT=http://127.0.0.1:29000 \
  python3 tests/pyloros/rebac_contract.py --package rustdrive --test sharing_nodes -- --nocapture
```

The script creates four users and an organization holding the first of them (Pyloros refuses grants to unknown accounts), runs `cargo test -p rustdrive-auth-pyloros --test rebac_contract` with `RUSTDRIVE_TEST_PYLOROS_{URL,CLIENT_ID,CLIENT_SECRET,USERS,ORG}` and `RUSTDRIVE_REQUIRE_PYLOROS=1`, and deletes the accounts (`--keep` leaves them). The suite uses the `rustdrive-service` client, whose graph holds the installed model; every case writes to fresh object ids and deletes its relationships afterwards, also when it fails, so the dev graph is left as it was. Without `RUSTDRIVE_TEST_PYLOROS_URL` the adapter's cases skip.

The cases cover inheritance down folders, each role's levels, sibling isolation, unknown users, drive organizers and members (with the root-folder `editor` grant that keeps phase-1 members' `write`, D-2.2), group and organization grants, bulk checks in input order and at 100 items, lookups paged in id order at 1 and 1,000 per page, page limits, idempotent writes and deletes, 100-operation batches, a move as one batch, and the hop and work limits answering undecided, never a denial, both for a single check and per item of a bulk check (whose decidable neighbours keep their decisions). On the adapter a limit case accepts only Pyloros' 503 as "undecided", so a timeout or lost connection cannot pass it.

### How long a bulk check takes

Pyloros v0.1.0 evaluates the items of a bulk check one after another in one transaction. An item costs as many SQL statements as its walk needs: about 19 for a file that a drive's owner reads through its folders, 1 for a file with a direct grant. So the duration grows with the number of items:

| State | Per item (owner) | 100 items | 25 items |
| --- | --- | --- | --- |
| Local dev stack | 1.2 ms | 120 ms | 32 ms |
| CI runner | about 2 ms | 200 ms | 50 ms (computed) |
| CI runner, slow runs | 7-9 ms | 0.7 s to over 1 s | about 230 ms (computed) |

`authz.pyloros.request_timeout_ms` (1 s) bounds each request, so a 100-item check could time out and answer 503. `RebacAuthz` therefore sends 25 items per request, at most 4 requests at a time ([authz.md](authz.md)). Do not raise the timeout to hide slow checks.

The slow runs match a stale plan in Pyloros' database. Its connections keep prepared statements, and a plan made while the relationship table was nearly empty scans the whole table until the table is next vacuumed or analyzed. A new install can be in that state right after a large import, until autovacuum runs (within about a minute by default). If checks stay slow, run `ANALYZE pyloros_object_relationships; ANALYZE pyloros_user_relationships;` in Pyloros' database. The measurements are in the [design](../openspec/changes/archive/2026-12-16-bound-bulk-check-latency/design.md).

## The entitlement directory

With `quotas.plan_source = "pyloros"` the plan sync ([quotas](quotas.md#the-plan-sync)) reads each
tenant's organization grants of product `rustdrive` from `GET /api/v1/admin/entitlements?
organization_id=<org>&product_key=rustdrive&page_size=200`, following `page` until `total`
grants were read (`PylorosEntitlementDirectory`, `crates/adapters/auth-pyloros/src/entitlements.rs`).
It uses the `authz.pyloros` service client with a client-credentials token of scope
`entitlements:read`.

At the pinned Pyloros (v0.1.0) the listing accepts only a Pyloros administrator's first-party
token: the service client's token gets 401. Every sync then records `unauthorized` and keeps the
cached plan. That is why `operator` is the default plan source, in which operators record plans
with `rustdrive admin quota plan`. Switching to `pyloros` needs a Pyloros release whose listing
accepts a service client with a read scope (a ROADMAP follow-up). Pyloros also sends no
outbound webhook for entitlement changes, so freshness comes from the sync interval and
`rustdrive admin quota sync`.

`tests/pyloros/entitlements_contract.py` checks the listing against the pinned image. As the
setup's administrator it grants an organization `pro`, `team` and a grant expiring in ten
minutes, plus a personal grant to a member. It then reads them with the adapter's query and
checks every field the adapter parses, the exact expiry and revocation (`status` `revoked`
with `revoked_at`). It also checks that the personal grant is not listed. Finally it asserts
that the service client's token is refused with 401, so the test fails once a new pin accepts it.

## CI

`.github/workflows/pyloros.yml`:

| Job | Runs |
| --- | --- |
| `offline` | `test_offline.py` |
| `gate` | Reports whether the `PYLOROS_READ_TOKEN` secret is available; without it, `contract` is skipped with a notice |
| `contract` | Builds the pinned Pyloros image and `cyberauth` from the private repository, starts Postgres, Pyloros and single-node RustFS from `deploy/compose.yaml`, runs `seed-dev.sh`, the model contract test, the `/mcp` contract test (once each as the seeded member, admin and guest), the ReBAC adapter contract suite, the authorization matrix and the listing and search budgets (`authz_matrix.py`), the two-node sharing test (task 2.5, `--package rustdrive --test sharing_nodes`), the entitlement listing contract test (`entitlements_contract.py`), `setup.sh --check`, then `test_setup.py` |

The workflow runs on pull requests and pushes to `main` that touch `deploy/pyloros/`, `tests/pyloros/`, `deploy/compose.yaml`, the ReBAC adapter (`crates/adapters/auth-pyloros/`), the contract suite, the in-memory evaluator, the `RebacPort` (`crates/application/src/ports/rebac.rs`) and the domain ReBAC types it sends (`crates/domain/src/rebac.rs`), `RebacAuthz` and the decision cache (`crates/application/src/authz/`), the outbox (`crates/application/src/outbox/`), the sharing use cases and their two-node test, the matrix and listing budget tests, the Pyloros clone script, the Rust setup action or the workflow itself, and on demand (`workflow_dispatch`). The image is built from the private Pyloros repository, so `contract` cannot run until the repository has the `PYLOROS_READ_TOKEN` secret (decision B6).
