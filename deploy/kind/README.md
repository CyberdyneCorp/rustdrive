# kind test environment

The phase-7 test cluster (task 4.8, decision S17): the Helm chart's reference topology (3 api and
2 worker pods, `deploy/helm/rustdrive/ci/reference.yaml`) on a local kind cluster, with every
dependency in-cluster. The nightly `scale.yml` job runs its load and chaos scenarios on it. It is
a regression signal with scaled thresholds, not the place the phase-7 targets are proven
(decision S18). Everything here is test-only: generated passwords, Vault in dev mode, and a test
identity provider.

Since phase 8 (task 8.2, decision T25) the release runs two shards: s0 on `postgres` (with its
delayed replica, and the catalog as the second database `rustdrive_catalog` on the same server)
and s1 on `postgres-s1`. The test issuer's organization is pre-placed on s0 and a second
organization on s1.

Since phase 9 (task 8.2, decision L19) both primaries are logical-replication peers for online
tenant moves: `wal_level = logical`, TLS from a test CA `kind_up.sh` generates, the
`rustdrive_replication` role admitted over TLS only, and a NetworkPolicy that limits the
primaries' egress to each other ([scaling.md](../../docs/ops/scaling.md#online-moves-between-shards)).

| File | What it runs |
| --- | --- |
| `cluster.yaml` | Cluster `rustdrive-p7`: one control plane and three workers, node image pinned by tag and digest (the `OPS_KIND_NODE_IMAGE` of `deploy/ops-tools.env`) |
| `postgres.yaml` | Shard s0: PostgreSQL primary (`postgres`) and a streaming replica (`postgres-replica`) that applies WAL with `recovery_min_apply_delay = 2s`; the catalog database `rustdrive_catalog` lives on the primary too |
| `postgres-s1.yaml` | Shard s1: a PostgreSQL primary alone (`postgres-s1`) |
| `postgres-peers.yaml` | The NetworkPolicy `postgres-shard-peers`: both primaries' egress is each other on 5432 (an online move's subscription) and cluster DNS, nothing else |
| `catalog-init.yaml` | The Job that migrates the catalog and both shards, runs `rustdrive admin catalog init` and `admin shard add s1`, and pre-places the two organizations (`admin tenant place`) |
| `rustfs.yaml` | A 4-pod erasure-coded RustFS StatefulSet (`rustfs`) and a Job that creates the `rustdrive` bucket |
| `vault.yaml` | Vault in dev mode (`vault`) and a Job that enables transit and creates `rustdrive-master` and `rustdrive-audit` |
| `test-issuer.yaml` | The `test_issuer` example (image stage `test-tools`) on the control-plane node's host network, minting tokens for both organizations |
| `helm/values.yaml` | Chart values layered over `ci/reference.yaml`: the test issuer's audience and roles client, and the two shards and the catalog in place of the single database |
| `smoke.sh` | The API smoke test, once per shard |

The images reuse the digests of `deploy/compose.yaml`. `scripts/check_image_pins.py
deploy/kind/*.yaml` checks that every image has a tag and a digest. The exceptions are
`rustdrive-test-tools:dev` and `rustdrive:dev` (the catalog-init Job), which are built locally
and loaded into the nodes (`imagePullPolicy: Never`).

## Usage

```sh
scripts/fetch_ops_tools.sh kind kubectl helm   # pinned tools into .compat/tools
KIND_BUILD=1 scripts/kind_up.sh                # build the images, create, install, wait
deploy/kind/smoke.sh                           # API smoke test
. .compat/kind/env && kubectl -n rustdrive get pods
scripts/kind_down.sh                           # delete the cluster and .compat/kind
```

`kind_up.sh` is idempotent: run it again to reuse the cluster, keep its Secrets and upgrade the
release. Without `KIND_BUILD=1`, it expects `rustdrive:dev` and `rustdrive-test-tools:dev` to exist
locally (`docker build -f deploy/image/Dockerfile --target runtime|test-tools`). `KIND_INSTALL=0`
stops after the dependencies. `KIND_CHART` points at another chart directory. The script works in
these steps:

1. It creates the cluster, writing its kubeconfig to `.compat/kind/kubeconfig`. `~/.kube/config`
   is not touched.
2. It loads both images into the nodes.
3. It generates the Secrets in namespace `rustdrive` once: `postgres-credentials`,
   `rustfs-credentials`, `vault-credentials`, the four that `ci/reference.yaml` names
   (`rustdrive-database`, `rustdrive-blob`, `rustdrive-api`, `rustdrive-kms`; the database one
   is shard s0's), `rustdrive-database-replica` (key `url`, pointing at `postgres-replica`),
   `rustdrive-catalog` (the `rustdrive_catalog` database on `postgres`) and
   `rustdrive-database-s1` (pointing at `postgres-s1`). The `test-issuer` ConfigMap holds the
   two organizations (`org`, `org_s1`) and the member's and admin's subjects. Phase 9 adds
   `postgres-logical-replication` (the `rustdrive_replication` password), `postgres-tls` (a
   server certificate for every PostgreSQL Service, issued by a test CA whose key is discarded)
   and `rustdrive-replication-s0` and `-s1` (each shard's `replication_url`, with
   `sslmode=verify-full` and the CA file the servers mount).
4. It applies the dependencies and waits until they are ready.
5. It checks that the replica is in recovery with a 2 s apply delay; on both primaries it
   creates `rustdrive_replication`, puts its `pg_hba.conf` lines first (`hostssl` from the pod
   network, everything else refused) and checks `wal_level = logical` and TLS; then it creates
   the catalog database unless it exists.
6. It reads the issuer's address and tokens.
7. It runs the catalog-init Job (replacing a finished one) and prints the registered shards.
8. It runs `helm upgrade --install rustdrive` with `--wait`.

The output in `.compat/kind/` is `token` (a member) and `admin-token` (an admin of the same,
fresh organization, placed on s0), `token-s1` and `admin-token-s1` (the same subjects in the
organization placed on s1), and `env`, which sets `KUBECONFIG`, `RUSTDRIVE_KIND_NAMESPACE`,
`RUSTDRIVE_KIND_ISSUER`, `RUSTDRIVE_KIND_ORG` and `RUSTDRIVE_KIND_ORG_S1`.

`kind_up.sh` refuses `kind`, `kubectl` and `helm` versions other than the pins of
`deploy/ops-tools.env` (decision S20), so a tool found on `PATH` instead of `.compat/tools/bin`
fails the run. `KIND_ALLOW_SYSTEM_TOOLS=1` accepts other versions.

`smoke.sh` checks that as many api pods run as the Deployment's `replicas` and port-forwards
each, checking `/readyz`. It then spreads one flow over the pods: it creates a folder, uploads
1 MiB into it, lists the folder, and downloads the file, which must match byte for byte. The
list and the download send the upload's `X-Rustdrive-Consistency` token (decision S7), so they
read their own write even once reads go to the delayed replica. It runs this flow as a member
of the s0 organization, then of the s1 organization (whose first request provisions its tenant
on s1, where it was pre-placed), and finally checks with `rustdrive admin tenant show`, run in
an api pod, that each organization is active on its shard. Then (phase 9) each primary must
reach the other with its replication URL over verified TLS and be refused without TLS, the
replica must reach RustFS while shard s1's primary must not (the NetworkPolicy holds), and
`rustdrive admin shard check-replication` must pass s0 → s1 and s1 → s0 in a worker pod.

## Notes

- **Test issuer.** The example names itself after the address it binds, so it runs on the host
  network of the control-plane node and binds that node's IP. `kind_up.sh` passes
  `http://<node IP>:9400` to the chart as `identity.issuer`. Its signing key lives in memory: if
  its pod restarts, run `kind_up.sh` again for new tokens and a new release configuration.
- **Vault** keeps its keys in memory (dev mode), so its pod must not be restarted while the
  release holds data. The chaos scenarios kill api, worker and RustFS pods, never Vault or
  Postgres.
- **Placement.** Postgres (both shards' primaries and s0's replica), Vault and the test issuer run on the
  control-plane node, which the chaos run never pauses, so the worker nodes hold only the
  release's pods and RustFS and any of them can be partitioned (`loadtest/chaos/kube.sh`).
- **Replica reads.** s0's replica runs, but the release reads from the primaries: with
  `database.shards.s0.replicaUrl` set, `rustdrive sync` (the load-test seed), which sends no
  consistency tokens, misses the folders it has just created behind the 2 s delay and fails
  with 409 `name_conflict`. The `rustdrive-database-replica` Secret exists for when the CLI
  carries tokens; until then the delay is only checked by `kind_up.sh` (`t|2s`).
- **Shards.** The catalog lives on s0's server, so stopping `postgres` stops the catalog as well;
  the `shard_down` chaos scenario stops `postgres-s1` only.
- **Authorization** uses the `postgres` backend (`ci/reference.yaml`). Pyloros in kind is
  optional (open question 5) and not provided here.
- **Memory.** Resource limits total about 11 GiB (Postgres ×3, RustFS ×4, 5 rustdrive pods) and
  fit a 16 GB runner. On Docker Desktop, give the VM at least 12 GB.
- **Names.** The node containers are `rustdrive-p7-control-plane` and `rustdrive-p7-worker{,2,3}`.
  `kind_down.sh` fails if any `rustdrive-p7-*` container is left after the delete.
