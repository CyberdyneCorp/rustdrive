# Operator guides

Guides for running Rustdrive on more than one node: scaling, storage reclamation, telemetry,
Kubernetes installation, and load and chaos testing. Configuration keys are listed in
[../operations.md](../operations.md); this directory explains how to operate them together.

| Guide | Covers |
| --- | --- |
| [`scaling.md`](scaling.md) | Multi-node topology, singleton failover, the optional read replica and consistency tokens |
| [`gc.md`](gc.md) | Blob garbage collection: modes (`off`, `dry_run`, `enforce`), grace period, holds, the missing-object alert |
| [`observability.md`](observability.md) | Health and readiness, tracing, metrics, logs, Sentry, dashboards and alerts |
| `coolify.md` | Deploying Pyloros and Rustdrive on one Coolify server, step by step |
| `helm.md` | Installing the chart, sizing the reference deployment, upgrades |
| [`operator-api.md`](operator-api.md) | The read-only operator API `/v1/operator/*`: endpoints, who may call it, what it never returns, its cache and rate limit |
| [`upgrades.md`](upgrades.md) | Release ordering of schema changes: expand, then contract in a later release (the legacy shard tables dropped by migration 1210) |
| `chaos.md` | The chaos harness and what it asserts |
| `reference-runs/` | The exit gate on the reference cluster: how to run it, and each run's reports |
| `loadtest/README.md` | Running the k6 load scenarios and the 5 GB resumable upload test |

Each guide is added by the phase-7 stream that builds what it describes
(`openspec/changes/phase-7-scale-ops/streams.md`, decision S19); a row without a link is not
written yet.

## Tools

The load, chaos, chart and alert tooling is pinned by version and SHA-256 in
[`deploy/ops-tools.env`](../../deploy/ops-tools.env): k6, kind (and the `kindest/node` image it
boots, by tag and digest), kubectl, Helm, the helm-unittest plugin and promtool. Pins exist for
`linux-amd64` (CI) and `darwin-arm64`.

```sh
scripts/fetch_ops_tools.sh              # every tool; or name some: scripts/fetch_ops_tools.sh helm promtool
export PATH="$PWD/.compat/tools/bin:$PATH"
export HELM_PLUGINS="$PWD/.compat/helm-plugins"
helm unittest deploy/helm/rustdrive
```

- Everything goes into `.compat/` (git-ignored, outside `target/`, which CI's Rust cache restores):
  `.compat/tools/<name>-<version>/`, a `bin/` directory of symlinks, `.compat/helm-plugins/` and
  the verified downloads in `.compat/downloads/`.
- Each download is checked against its pin before anything is extracted. A mismatch deletes the
  download and fails the run.
- A tool already installed from the pinned checksum is skipped, so a second run downloads
  nothing. Changing a pin installs that tool again.
- helm-unittest is unpacked from its verified release tarball into `.compat/helm-plugins/unittest`.
  Do not use `helm plugin install <url>`: it would fetch an unverified copy.
- A tool counts as installed only when its stamp matches the pin and its binary (or the plugin's
  `plugin.yaml`) is present; a missing `tools/bin` symlink is recreated without a download.
- Overrides: `OPS_TOOLS_DIR` (install directory), `OPS_TOOLS_PLATFORM` (`linux-amd64` or
  `darwin-arm64`), `OPS_TOOLS_ENV_FILE` (another pins file), and any `OPS_*` pin set in the
  environment. Install directories are not per platform: fetching another platform's tools
  (for example `OPS_TOOLS_PLATFORM=linux-amd64` on a Mac) needs its own `OPS_TOOLS_DIR`, or it
  replaces the local binaries.

To update a tool, change its version, URLs and checksums together in `deploy/ops-tools.env`,
taking the checksums from the project's published checksum file (for example
`k6-<version>-checksums.txt`, `kind-linux-amd64.sha256sum`, `kubectl.sha256`,
`helm-<version>-linux-amd64.tar.gz.sha256sum`, Prometheus' `sha256sums.txt`, or the release
asset digests of helm-unittest), then run `scripts/fetch_ops_tools.sh`. Variable names start with
`OPS_` because the tools read their own prefixes (`K6_*`, `HELM_*`, `KIND_*`) as options.

CI: `.github/workflows/ops-early.yml` fetches every tool twice (the second run must download
nothing), runs each one, and runs the script's tests.

## Metrics contract

[`deploy/observability/metrics.yaml`](../../deploy/observability/metrics.yaml) lists every metric
that dashboards, alerts and tests rely on: name, type, unit, labels (and the allowed values of
enumerated labels), the roles whose nodes expose it, an optional condition (for example
`hooks.endpoint is set`), the owning stream and the help text. Histogram buckets in the contract
are the buckets the exporter configures.

```sh
python3 scripts/check_metrics_contract.py              # the contract, deploy/dashboards and deploy/alerts
python3 scripts/check_metrics_contract.py path/to/rules.yaml
```

The check fails when the contract is malformed (a metric without an owner, a counter not ending in
`_total`, a unit that does not match the name, a histogram without increasing buckets, an unknown
role) and when a dashboard or rule file (`*.json`, `*.yaml`, `*.yml`, `*.rules`, `*.jsonnet`,
`*.libsonnet`, `*.md`) names a `rustdrive_*` metric the contract does not list. Any other file
under the checked directories fails as an unrecognised type, so a new format cannot skip the
check unnoticed. A histogram's `_bucket`, `_sum` and `_count` series and a summary's `_sum` and
`_count` series count as listed. It needs PyYAML.

- Recording rules: in a `level:metric:operations` name, the metric part must be a contract name,
  with or without its `_total` suffix (`job:rustdrive_http_requests:rate5m` is fine,
  `job:rustdrive_http_requestz:rate5m` fails).
- Regex name selectors: `{__name__=~"rustdrive_gc_.*"}` passes when its literal prefix (up to
  `.*` or `.+`) starts some contract name. Prefer listing names explicitly.

To add a metric, add it to the contract in the same change that records it, then reference it from
dashboards or alerts. A scrape test (`crates/bin/rustdrive/tests/metrics_contract.rs`, phase-7
W2-METRICS) checks that a node exposes every contract metric of its roles.

The throughput counters (`rustdrive_upload_bytes_total`, `rustdrive_download_bytes_total`, by
`interface`) count plaintext bytes through the encrypting and decrypting streams, so a 1 GB
download raises the serving node's counter by 1 GB whichever interface served it.
