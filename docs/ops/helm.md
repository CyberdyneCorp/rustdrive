# Deploying Rustdrive with Helm

The chart in `deploy/helm/rustdrive` runs every role of the `rustdrive` binary as its own
Deployment, from one image built from `deploy/image/Dockerfile` (phase 7, decisions S15 and S16).
This guide covers the image, installation, the reference sizing, upgrades, and how the chart is
tested. Settings themselves are described in [operations.md](../operations.md).

## The image

```sh
docker build -f deploy/image/Dockerfile --target runtime -t rustdrive:0.1.0 .
```

| Stage | What it holds |
| --- | --- |
| `chef` | The `rust` image of `rust-toolchain.toml`'s channel, pinned by tag and digest, plus the `cargo-chef` release binary (version and SHA-256 per architecture in the Dockerfile) |
| `planner`, `deps` | `cargo chef prepare` writes the dependency recipe; `cargo chef cook --release --locked -p rustdrive --bin rustdrive` compiles every dependency into a layer that changes only when the recipe (manifests, `Cargo.lock`) does |
| `builder` | The workspace on top of `deps`: `cargo build --release --locked -p rustdrive` with `SQLX_OFFLINE=true` |
| `runtime` (default) | Distroless `cc` (Debian 13), the binary at `/usr/local/bin/rustdrive` as the entrypoint, user `65532:65532`. No shell, no package manager |
| `test-tools` | `runtime` plus the `test_issuer` example, for the kind test cluster only; never deploy it |

The build context is an allowlist (`.dockerignore`): the workspace manifests, `crates/`,
`migrations/`, `migrations-catalog/`, `.sqlx/`, `wit/` and `docs/`. `rust-toolchain.toml` stays out because it would
make rustup fetch clippy and rustfmt; `helm.yml` checks that the builder tag matches its channel,
and `scripts/check_image_pins.py deploy/image/Dockerfile` that every `FROM` has a tag and a
digest. To move to a new toolchain or base image, change the tag and the digest together
(`docker buildx imagetools inspect <image>:<tag>` prints the index digest).

The dependency layer is what makes CI builds affordable. `helm.yml` keeps BuildKit's layers in the
GitHub cache (`cache-to: type=gha,mode=max`), which exports layers but never `--mount=type=cache`
directories, so dependencies live in the cooked layer rather than in a cache mount: a change to
workspace code alone restores `deps` from the cache and recompiles only the workspace crates. A
change to `Cargo.lock` or a manifest re-cooks every dependency (a cold release build).

CI builds the image and loads it into kind; it is not pushed to a registry (open question 8):
push it to your own registry and set `image.repository`, `image.tag` and `image.digest`.

## Installing

1. **Dependencies.** Rustdrive needs PostgreSQL, an S3-compatible store (RustFS), Pyloros (or the
   `postgres` authorization backend for development), a KMS (Vault Transit) and, for file
   requests, ClamAV. The chart installs none of them: point `config` at them.
2. **Secrets.** Create one Kubernetes Secret per credential, by hand or through your secret
   store's operator (External Secrets, Vault Secrets Operator, Sealed Secrets), and reference
   each key under `secrets`. The chart never takes secret values.

   ```sh
   kubectl -n rustdrive create secret generic rustdrive-db \
     --from-literal=url='postgres://rustdrive:...@postgres:5432/rustdrive'
   ```

3. **Values.** A minimal production file:

   ```yaml
   image: {repository: registry.example/rustdrive, tag: 0.1.0, digest: sha256:...}
   hosts:
     app: drive.example.com
     sites: rustdrive-sites.example
   ingress: {enabled: true, className: nginx, app: {tlsSecretName: drive-tls}}
   config:
     blob: {endpoint: https://rustfs.storage.svc:9000, access_key_id: rustdrive}
     identity: {issuer: https://id.example.com, resource_url: https://drive.example.com}
     kms: {backend: vault-transit, vault_addr: https://vault.example.com}
     authz: {backend: pyloros, pyloros: {url: https://pyloros.example.com, client_id: rustdrive}}
     api: {trusted_proxies: ["10.0.0.0/8"]}
   secrets:
     database.url: {secretName: rustdrive-db, key: url}
     blob.secret_access_key: {secretName: rustdrive-blob, key: secret}
     api.signing_key: {secretName: rustdrive-api, key: signing_key}
     kms.vault_token: {secretName: rustdrive-kms, key: token}
     authz.pyloros.client_secret: {secretName: rustdrive-pyloros, key: secret}
   ```

4. **Install.** `helm install rustdrive deploy/helm/rustdrive -n rustdrive -f values.yaml`. The
   `migrate` hook Job applies the schema first; the pods start once it has finished.

`deploy/helm/rustdrive/ci/reference.yaml` (the phase-7 reference topology), `ci/all-roles.yaml`
(every role, both ingresses, autoscaling) and `ci/two-shards.yaml` (a catalog database and two
shards, [below](#shards)) are complete examples.

## Values

| Block | Meaning |
| --- | --- |
| `image` | Repository, tag (default: the chart's `appVersion`), optional `sha256:` digest, pull policy |
| `hosts.app` | Public host of the api, dav and mcp roles (and the web app through `ingress.app.defaultBackend`) |
| `hosts.s3` | Public host of the s3 role; S3 clients need a host of their own |
| `hosts.sites` | Domain sites are published under (`<slug>.<hosts.sites>`); rendered as `sites.domain`. Must be a different registrable domain from the app (below) |
| `config` | Non-secret settings by section, exactly as in the TOML file: rendered into the `<release>-config` ConfigMap as `RUSTDRIVE_<SECTION>__<KEY>` variables. Lists are rendered as JSON, numbers exactly, `null` leaves a setting at its default |
| `configToml` | Optional TOML file for settings no variable can name, such as `[jobs.kinds."trash.purge"]`; mounted at `/etc/rustdrive/rustdrive.toml` (`RUSTDRIVE_CONFIG`). Variables override it, and the binary refuses secrets in it |
| `secrets` | `<setting>: {secretName, key}` for each secret setting; mounted read-only under `/var/run/secrets/rustdrive/<setting>` and passed as `RUSTDRIVE_<SETTING>_FILE`. A `null` entry removes a secret a values file layered below set |
| `database` | The shard form (phase 8): `catalog` (`url`, `maxConnections`) and `shards.<id>` (`url`, `auditUrl`, `replicaUrl`, `maxConnections`, `lockConnections`, `replicaMaxWaitMs`); see [Shards](#shards) |
| `roles.<role>` | `enabled`, `replicas`, `port` (not for `worker`), `resources`, `autoscaling`, `pdb`, `readinessProbe`, `livenessProbe`, `strategy`, `podAnnotations`, `nodeSelector`, `tolerations`, `affinity`, `extraEnv` |
| `roles.hooks.networkPolicy` | `callers` (roles allowed to reach the hooks port; default every role that commits uploads: api, s3, dav, mcp, worker) and `metricsFrom` (peers allowed on the metrics port) |
| `migrations` | The migrate hook Job: `enabled`, `backoffLimit`, `activeDeadlineSeconds`, `resources` |
| `ingress` | `enabled`, `className`, `annotations`, `app.tlsSecretName`, `app.defaultBackend`, `sites.tlsSecretName` (a wildcard certificate) |
| `ports.metrics` | Port of every pod's `/metrics` listener (`observability.metrics_addr`), default 9464 |
| `podSecurityContext`, `containerSecurityContext` | Applied to every pod: non-root UID 65532, `RuntimeDefault` seccomp, read-only root filesystem, no capabilities, no privilege escalation |

Secret settings: `database.url`, `database.audit_url`, `database.replica_url`,
`blob.secret_access_key`, `api.signing_key`, `identity.introspection_client_secret`,
`kms.vault_token`, `kms.local_key` (the `kms.local_key_file` key file, tests only),
`authz.pyloros.client_secret`, `hooks.token`, `ipfs.cluster_token`, `arweave.wallet` (the
`arweave.wallet_file` JWK file), `observability.sentry_dsn` and `ai.api_key`. Each is passed as
`RUSTDRIVE_<SETTING>_FILE`, a setting the binary reads (`scripts/test_chart_secret_settings.py`
checks the list against the binary's configuration both ways). Rendering fails when `config` holds one of these settings or its `_file` form,
when `secrets` names anything else, when `config` sets a value the chart derives (`*.listen`,
`observability.metrics_addr`, `sites.domain`, `hooks.endpoint`), and when a `config` key is not
lower case: settings are snake_case, and the loader lower-cases variable names, so
`config.database.URL` would otherwise reach `database.url` past the checks. It also fails when the
hooks role is enabled without `secrets.hooks.token`. The catalog's and the shards' connection
strings are not `secrets` entries: they go under `database` ([Shards](#shards)).

Each pod mounts only the configured secrets its role needs:

| Role | Secrets it mounts |
| --- | --- |
| api, s3, dav, mcp | `database.url`, `database.replica_url`, `database.catalog.url`, each shard's `url` and `replica_url`, `blob.secret_access_key`, `kms.vault_token`, `kms.local_key`, `observability.sentry_dsn`, `api.signing_key`, `identity.introspection_client_secret`, `authz.pyloros.client_secret` |
| worker | `database.url`, `database.replica_url`, `database.catalog.url`, each shard's `url`, `replica_url` and `audit_url`, `blob.secret_access_key`, `kms.vault_token`, `kms.local_key`, `observability.sentry_dsn`, `authz.pyloros.client_secret`, `database.audit_url` (the audit chain writer), `ipfs.cluster_token`, `arweave.wallet` (phase-6 C11: only the worker signs with the wallet), `ai.api_key` (only the worker calls the AI model gateway) |
| sites | `database.url`, `database.replica_url`, `database.catalog.url`, each shard's `url` and `replica_url`, `blob.secret_access_key`, `kms.vault_token`, `kms.local_key`, `observability.sentry_dsn` (phase-6 C16: no identity, authorization or signing secret) |
| hooks | `hooks.token` |
| migrate Job | the `database.*` secrets, every shard's and the catalog's included |

A role in `roles.hooks.networkPolicy.callers` also gets `hooks.token` and `hooks.endpoint` (the
hooks Service) while the hooks role is enabled.

### Shards

Phase 8 (decision T25; [sharding/README.md](sharding/README.md)) spreads tenants over several
PostgreSQL clusters. Without a `database` block the chart renders the single-database form
(`secrets.database.url`): one shard, `s0`, with the catalog in its database. The shard form
names a Secret per connection:

```yaml
database:
  catalog:
    url: {secretName: rustdrive-catalog, key: url}    # optional: else the catalog lives in s0
    maxConnections: 4                                  # optional, database.catalog.max_connections
  shards:
    s0:
      url: {secretName: rustdrive-db-s0, key: url}
      replicaUrl: {secretName: rustdrive-db-s0-replica, key: url}   # optional
      auditUrl: {secretName: rustdrive-db-s0-audit, key: url}       # optional, worker pods only
      maxConnections: 16          # optional pool sizes, database.shards.<id>.* (operations.md)
      lockConnections: 32
      replicaMaxWaitMs: 200
    s1:
      url: {secretName: rustdrive-db-s1, key: url}
```

- Every connection string is a Secret reference, mounted as a file under
  `/var/run/secrets/rustdrive/database.shards.<id>.<setting>` (or `database.catalog.url`) and
  passed as `RUSTDRIVE_DATABASE__SHARDS__<ID>__URL_FILE` and so on, which the binary maps back
  to the shard (`config/shards.rs`). No ConfigMap holds one; the pool sizes are the only
  database settings in it.
- Each role mounts a shard's secrets as it would the single-database ones: `url` and
  `replica_url` on every role that reaches a database, `audit_url` on workers alone, nothing on
  hooks pods. Each node serves every configured shard; `config.worker.shards` narrows the shards
  a worker runs jobs and singletons for.
- Shard IDs follow `^[a-z][a-z0-9]{0,15}$`; `values.schema.json` and the template refuse
  anything else, and a shard without `url`.
- Rendering fails when `secrets` holds `database.url`, `database.audit_url` or
  `database.replica_url` beside `database.shards` (the binary refuses both forms), when
  `secrets.database.catalog.url` is set (use `database.catalog.url`), and when `config` sets
  anything under `database.shards` or `database.catalog`.
- The migrate hook Job stays one Job: `rustdrive migrate` migrates the catalog, then every
  configured shard (four at a time), and fails the install or upgrade when any of them fails.
- The chart configures shards; it does not register them. Before the first install with shards,
  or when adding one, run `rustdrive admin catalog init` (once, for the shards that hold tenants)
  and `rustdrive admin shard add <id> --url-file <file>` (for an empty database) with the same
  configuration, as [sharding/README.md](sharding/README.md) describes: a node routes only to
  registered shards whose database claims the shard's ID. The kind cluster does this in a Job
  (`deploy/kind/catalog-init.yaml`).
- A layered values file switches a single-database values file to shards by removing the old
  secret with `null` (`secrets: {database.url: null}`), as `deploy/kind/helm/values.yaml` does
  over `ci/reference.yaml`. A removal must name a known secret setting: a misspelled one fails
  rendering rather than removing nothing.
- Online moves (phase 9) need two more Secrets per shard, [below](#online-moves).

#### Online moves

An online tenant move (phase 9, decision L12; [sharding/online-moves.md](sharding/online-moves.md))
replicates the tenant's rows from the source shard's server to the destination's with a
PostgreSQL subscription. Two connection strings per shard drive it, each a Secret reference:

```yaml
database:
  shards:
    s0:
      url: {secretName: rustdrive-db-s0, key: url}
      # database.shards.s0.replication_url: how the other shards' subscriptions reach s0 as a
      # source. Role rustdrive_replication, sslmode=verify-full, sslrootcert a path on the
      # destination servers.
      replicationUrlSecret: {secretName: rustdrive-db-s0-replication, key: url}
      # database.shards.s0.move_admin_url: the schema owner that creates and drops s0's
      # publications and subscriptions. Optional: unset, the mover uses the shard's url.
      moveAdminUrlSecret: {secretName: rustdrive-db-s0-move-admin, key: url}
```

- Both are mounted on the **worker pods only**, as files under
  `/var/run/secrets/rustdrive/database.shards.<id>.{replication_url,move_admin_url}`, and
  passed as `RUSTDRIVE_DATABASE__SHARDS__<ID>__REPLICATION_URL_FILE` and
  `…__MOVE_ADMIN_URL_FILE`, which the binary reads (`config/shards.rs`). The api, s3, dav,
  mcp, sites and hooks pods and the migrate Job never mount them, and no ConfigMap holds them
  (`tests/online_moves_test.yaml`). Run `rustdrive admin tenant move`, `admin shard
  check-replication` and `rustdrive migrate --abort-online-moves` in a worker pod.
- A value instead of a `{secretName, key}` reference fails rendering, as does any
  `config.database.shards` entry.
- A shard without `replicationUrlSecret` cannot be the source of an online move: `--mode auto`
  moves its tenants fenced, `--mode online` refuses. Configure it on every shard that may be a
  source.
- The binary refuses to start when a `replication_url` lacks `sslmode=verify-full` unless
  `config.move.online.allow_insecure_transport` is true, which kind and CI may set and
  production must not.
- The chart configures the connections; the database servers need the prerequisites of
  [scaling.md](scaling.md#online-moves-between-shards) (`wal_level = logical`, the
  `rustdrive_replication` role, `hostssl` in `pg_hba.conf`, TLS, and a network path on 5432
  between the shard servers). Check them with `rustdrive admin shard check-replication <from>
  <to>` in a worker pod.

### Domains

The chart creates two Ingresses: `<release>-app` (api paths `/v1`, `/openapi.json` and
`/.well-known/oauth-protected-resource`; mcp `/mcp` and its protected-resource document; dav
`/dav`; anything else to `ingress.app.defaultBackend`; s3 on `hosts.s3`) and `<release>-sites`
(`hosts.sites` and `*.hosts.sites` to the sites role). A disabled role has no route, and
`hosts.app` gets no rule when none of api, mcp and dav runs and there is no default backend.

Rendering fails when `hosts.sites` shares a registrable domain with `hosts.app`, `hosts.s3` or the
host of `links.public_base_url`, `file_requests.public_base_url`, `identity.resource_url`,
`mcp.resource_url` or any `api.cors_allowed_origins` entry: a site's scripts would otherwise be
same-site with the app. `app.example.com` with `sites.example.com` fails; `app.example.com` with
`example-sites.net` passes. A public URL without a scheme (`drive.example.com`) has no host to
compare and fails rendering too. The sites role repeats the check at startup (phase-6 C16).

### Public suffix list

Registrable domains come from `deploy/helm/rustdrive/files/public_suffix_list.dat`: the list the
`psl` crate 2.1.273 bundles (`data/rules.txt`, SHA-256
`9c416c21647f93a9e99b4a09e13dd4d00501d727066e116715faeaef3c033de5`), with LF line endings and a
header, so the chart and the sites role agree. The committed file's SHA-256 is
`93f72f8508b68b5d687ee9b987cc6d074d17f5bf1365be2b399c37e9f074953a`; `helm.yml` checks it. To
refresh it when the `psl` crate is bumped: take the new crate's `data/rules.txt`, convert CRLF to
LF, keep the header (updating the version and checksum), and record the new SHA-256 here and in
`PSL_SHA256` of `.github/workflows/helm.yml`.

### The hooks role

The hooks pods (decision S16) run with no service-account token, a read-only root filesystem, no
capabilities and the `RuntimeDefault` seccomp profile, like every pod of the chart. On top of
that a NetworkPolicy denies them all egress, DNS included (the hooks role needs no database, KMS
or network), and admits connections to the hooks port only from the pods of
`roles.hooks.networkPolicy.callers`, which may not be empty: an ingress rule without peers would
admit every pod of the cluster, so the schema and the template refuse it. The policy needs a CNI
that enforces NetworkPolicy (Calico,
Cilium, kindnet in kind ≥ 0.24); without one it is silently ignored.

## Reference deployment

The reference topology of the phase-7 load targets is 3 api and 2 worker pods
(`ci/reference.yaml`); add s3, dav, mcp, sites and hooks as needed. Starting points per pod:

| Role | Requests | Limit | Notes |
| --- | --- | --- | --- |
| api | 500m CPU, 512 MiB | 1 GiB | Scale out on CPU or on download throughput (`autoscaling.downloadBytes`, through a custom-metrics adapter exposing the per-pod rate of `rustdrive_download_bytes_total`) |
| worker | 500m CPU, 512 MiB | 1 GiB | Two replicas give a standby for every singleton; jobs spread by `jobs.concurrency` slots |
| s3, sites | 500m / 250m CPU, 512 / 256 MiB | 1 GiB / 512 MiB | Streaming roles: scale like api |
| dav, mcp | 250m CPU, 256 MiB | 512 MiB | |
| hooks | 500m CPU, 512 MiB | 1 GiB | Each run may take `hooks.memory_bytes` (64 MiB) of linear memory: keep the limit above runs in parallel × that |

PostgreSQL must accept the sum of every pod's pool (`database.max_connections`, 24 by default)
plus the migrate Job: 5 pods need about 125 connections. With shards, each shard's server takes
the pools of every pod that serves it (`database.shards.<id>.max_connections`, plus the
workers' singleton locks), and the catalog's server `database.catalog.max_connections` per pod;
[scaling.md](scaling.md#two-shards) sizes the two-shard topology. Lower `database.max_connections` on pods
without the worker role if the server is small. The chart adds no PgBouncer; if you put one in
front of the primary, it must run in session mode (advisory locks and `LISTEN`).

## Upgrades

`helm upgrade` runs the migrate Job first (`pre-upgrade` hook, `rustdrive migrate`; sqlx holds
its advisory lock, so concurrent runs serialize) and fails before touching any Deployment if it
fails. Migrations are forward-only. The Deployments then roll one pod at a time
(`maxSurge: 1`, `maxUnavailable: 0`): a new pod receives traffic only once ready, and an old pod
first sleeps in `preStop` for `shutdown.readiness_grace_seconds` (so endpoints drop it), then
serves `/readyz` 503 for the same grace, then drains for at most `shutdown.drain_seconds`.
`terminationGracePeriodSeconds` is twice the grace plus the drain plus 10 s. A
PodDisruptionBudget per role (`maxUnavailable: 1`) keeps node drains to one pod at a time.
`roles.<role>.strategy` replaces a role's Deployment strategy. With `config.ipfs.mode: sidecar`
the worker is rendered with `Recreate` (one sidecar worker at a time, phase-6 decision C7: a
surged worker would hold its IPFS work and stay unready, so the rollout would never finish), and
rendering fails if `roles.worker.strategy` asks for anything else. A
change of `config` or `configToml` changes each pod's `checksum/config` annotation and rolls the
pods.

Probes: every role is probed on the metrics port (`ports.metrics`), which serves `/healthz` and
`/readyz` for every role of the process (decision S10). `/readyz` checks the role's dependencies
by name (see [operations.md](../operations.md#health-and-readiness)) and answers 503 from the
stop signal on, so a stopping pod of any role leaves its Service before it stops accepting.
Readiness probes allow 3 s (`timeoutSeconds`), above `api.probe_timeout_ms`, so a slow dependency
shows up as a named 503 rather than a kubelet timeout. Kubelet probes are not subject to the
hooks NetworkPolicy. The probe objects are plain values
(`roles.<role>.readinessProbe`, `livenessProbe`) and can be overridden per role.

## Testing the chart

Tools come pinned from `scripts/fetch_ops_tools.sh` (decision S20):

```sh
scripts/fetch_ops_tools.sh helm helm-unittest kind kubectl
export PATH="$PWD/.compat/tools/bin:$PATH" HELM_PLUGINS="$PWD/.compat/helm-plugins"
helm lint --strict deploy/helm/rustdrive -f deploy/helm/rustdrive/ci/reference.yaml
helm unittest deploy/helm/rustdrive
```

The suites in `deploy/helm/rustdrive/tests/` check one Deployment per enabled role and nothing
for a disabled one, replicas, resources, autoscalers and budgets (task 4.1); the domain check
(4.3); the hooks isolation (4.5); that no ConfigMap holds a secret setting in any spelling, that
secrets mount as `*_FILE` and that each role mounts exactly its own (4.2, `secrets_test.yaml`); and
a snapshot of the reference topology; and the catalog and shard databases (8.1,
`shards_test.yaml`): one and two shards render, every shard and catalog secret is a `*_FILE`
mount, no ConfigMap holds a connection string, the migrate Job is one Job for every database,
and a bad shard ID or both database forms fail; and the online-move secrets (phase-9 8.1,
`online_moves_test.yaml`): each shard's `replicationUrlSecret` and `moveAdminUrlSecret` mount as
`*_FILE` on the worker pods and on no other role, the migrate Job or a ConfigMap, and a value
in place of a Secret reference fails. After a deliberate change to the
rendering, update the snapshot with `helm unittest -u deploy/helm/rustdrive` and commit it.
`.github/workflows/helm.yml` also dry-runs every `ci/*.yaml` rendering against a kind API server
and builds the image. Installing the reference topology on kind with its dependencies is
`scripts/kind_up.sh` (task 4.8).
