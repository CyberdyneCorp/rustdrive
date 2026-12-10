# kind test environment

The phase-7 test cluster (task 4.8, decision S17): the Helm chart's reference topology (3 api and
2 worker pods, `deploy/helm/rustdrive/ci/reference.yaml`) on a local kind cluster, with every
dependency in-cluster. The nightly `scale.yml` job runs its load and chaos scenarios on it. It is
a regression signal with scaled thresholds, not the place the phase-7 targets are proven
(decision S18). Everything here is test-only: generated passwords, Vault in dev mode, and a test
identity provider.

| File | What it runs |
| --- | --- |
| `cluster.yaml` | Cluster `rustdrive-p7`: one control plane and three workers, node image pinned by tag and digest (the `OPS_KIND_NODE_IMAGE` of `deploy/ops-tools.env`) |
| `postgres.yaml` | PostgreSQL primary (`postgres`) and a streaming replica (`postgres-replica`) that applies WAL with `recovery_min_apply_delay = 2s` |
| `rustfs.yaml` | A 4-pod erasure-coded RustFS StatefulSet (`rustfs`) and a Job that creates the `rustdrive` bucket |
| `vault.yaml` | Vault in dev mode (`vault`) and a Job that enables transit and creates `rustdrive-master` and `rustdrive-audit` |
| `test-issuer.yaml` | The `test_issuer` example (image stage `test-tools`) on the control-plane node's host network |
| `helm/values.yaml` | Chart values layered over `ci/reference.yaml`: the test issuer's audience and roles client |
| `smoke.sh` | The API smoke test |

The images reuse the digests of `deploy/compose.yaml`. `scripts/check_image_pins.py
deploy/kind/*.yaml` checks that every image has a tag and a digest. The exception is
`rustdrive-test-tools:dev`, which is built locally and loaded into the nodes
(`imagePullPolicy: Never`).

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
   (`rustdrive-database`, `rustdrive-blob`, `rustdrive-api`, `rustdrive-kms`), and
   `rustdrive-database-replica` (key `url`, pointing at `postgres-replica`).
4. It applies the dependencies and waits until they are ready.
5. It checks that the replica is in recovery with a 2 s apply delay.
6. It reads the issuer's address and tokens.
7. It runs `helm upgrade --install rustdrive` with `--wait`.

The output in `.compat/kind/` is `token` (a member) and `admin-token` (an admin of the same,
fresh organization), and `env`, which sets `KUBECONFIG`, `RUSTDRIVE_KIND_NAMESPACE` and
`RUSTDRIVE_KIND_ISSUER`.

`kind_up.sh` refuses `kind`, `kubectl` and `helm` versions other than the pins of
`deploy/ops-tools.env` (decision S20), so a tool found on `PATH` instead of `.compat/tools/bin`
fails the run. `KIND_ALLOW_SYSTEM_TOOLS=1` accepts other versions.

`smoke.sh` checks that as many api pods run as the Deployment's `replicas` and port-forwards
each, checking `/readyz`. It then spreads one flow over the pods: it creates a folder, uploads
1 MiB into it, lists the folder, and downloads the file, which must match byte for byte. The
list and the download send the upload's `X-Rustdrive-Consistency` token (decision S7), so they
read their own write even once reads go to the delayed replica.

## Notes

- **Test issuer.** The example names itself after the address it binds, so it runs on the host
  network of the control-plane node and binds that node's IP. `kind_up.sh` passes
  `http://<node IP>:9400` to the chart as `identity.issuer`. Its signing key lives in memory: if
  its pod restarts, run `kind_up.sh` again for new tokens and a new release configuration.
- **Vault** keeps its keys in memory (dev mode), so its pod must not be restarted while the
  release holds data. The chaos scenarios kill api, worker and RustFS pods, never Vault or
  Postgres.
- **Placement.** Postgres (primary and replica), Vault and the test issuer run on the
  control-plane node, which the chaos run never pauses, so the worker nodes hold only the
  release's pods and RustFS and any of them can be partitioned (`loadtest/chaos/kube.sh`).
- **Replica reads.** The replica runs, but the release does not read from it yet: the binary
  has no `database.replica_url` until W2-REPLICA (decision S7). W2-REPLICA adds one line to
  `helm/values.yaml`, `secrets: {database.replica_url: {secretName: rustdrive-database-replica,
  key: url}}`; the Secret already exists. Until then the 2 s delay is only checked by
  `kind_up.sh` (`t|2s`), not exercised by reads.
- **Authorization** uses the `postgres` backend (`ci/reference.yaml`). Pyloros in kind is
  optional (open question 5) and not provided here.
- **Memory.** Resource limits total about 10 GiB (Postgres ×2, RustFS ×4, 5 rustdrive pods) and
  fit a 16 GB runner. On Docker Desktop, give the VM at least 12 GB.
- **Names.** The node containers are `rustdrive-p7-control-plane` and `rustdrive-p7-worker{,2,3}`.
  `kind_down.sh` fails if any `rustdrive-p7-*` container is left after the delete.
