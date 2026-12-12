# Rustdrive task runner. `just` lists the recipes; `just <recipe> --help` is not a thing, read
# the comment above each recipe instead. Every recipe runs a command the CI workflows also run
# (docs/ci.md), so a green `just gate` locally predicts a green `ci.yml`.

set dotenv-load := false
set positional-arguments := true

# PostgreSQL for the database tests: the dev stack's (deploy/compose.yaml) unless overridden.
export RUSTDRIVE_TEST_DATABASE_URL := env_var_or_default("RUSTDRIVE_TEST_DATABASE_URL", "postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive")

# Smaller, faster debug builds (the CI's settings).
export CARGO_INCREMENTAL := env_var_or_default("CARGO_INCREMENTAL", "0")
export CARGO_PROFILE_DEV_DEBUG := env_var_or_default("CARGO_PROFILE_DEV_DEBUG", "line-tables-only")
export CARGO_PROFILE_TEST_DEBUG := env_var_or_default("CARGO_PROFILE_TEST_DEBUG", "line-tables-only")

compose := "docker compose -f deploy/compose.yaml"

# The native logical-replication pair's data, as an absolute path: tests run from their crate's
# directory and call the pair's control command.
pair := "PG_LOGICAL_MODE=native PG_LOGICAL_DIR=" + justfile_directory() + "/.pair scripts/pg_logical_pair.sh"

# List the recipes.
default:
    @just --list --unsorted

# --- build ------------------------------------------------------------------------------------

# Build the whole workspace (debug).
build:
    cargo build --locked --workspace

# Build the `rustdrive` binary in release mode, with the TUI.
release:
    cargo build --locked --release -p rustdrive --features tui

# Build the web app (static files in web/build).
web-build: web-install
    cd web && npm run build

# Install the web app's dependencies exactly as locked.
web-install:
    cd web && npm ci

# --- check ------------------------------------------------------------------------------------

# Format the Rust code.
fmt:
    cargo fmt --all

# Check formatting, lints and the repository rules (no tests).
check:
    cargo fmt --all --check
    cargo clippy --locked --workspace --all-targets -- -D warnings
    python3 scripts/check_dependency_direction.py
    python3 scripts/check_complexity_gate.py
    python3 scripts/check_image_pins.py
    openspec validate --all --strict

# Clippy with warnings as errors (includes the cognitive-complexity limit of 15).
clippy:
    cargo clippy --locked --workspace --all-targets -- -D warnings

# Lint the workflows and shell scripts.
lint-ci:
    actionlint
    shellcheck $(git ls-files '*.sh')

# --- test -------------------------------------------------------------------------------------

# Database tests use RUSTDRIVE_TEST_DATABASE_URL (the dev stack's by default); tests whose
# service is not configured skip themselves.
# Run the workspace tests (extra arguments go to cargo test).
test *args:
    cargo test --locked --workspace --no-fail-fast "$@"

# Run one package's tests, optionally one test target: `just test-pkg rustdrive-postgres tree`.
test-pkg package target="":
    cargo test --locked -p {{ package }} {{ if target == "" { "" } else { "--test " + target } }}

# Run the application, API and client suites over the in-memory ReBAC graph, as `test-rebac-authz` does.
test-rebac:
    RUSTDRIVE_TEST_AUTHZ=rebac cargo test --locked -p rustdrive-application -p rustdrive-http -p rustdrive-client

# Run the web app's type check, lint, unit tests and build.
web-test: web-install
    cd web && npm run check && npm run lint && npx vitest run && npm run build

# Run the Playwright suite against the fake API.
web-e2e: web-install
    cd web && npx playwright test

# Run the Playwright suite against real nodes and the dev stack (`just stack-up` and `just stack-serve` first).
web-stack:
    cd web && npm run test:stack

# Run the CLI examples of docs/cli.md (in process, over fakes).
test-cli-docs:
    cargo test --locked -p rustdrive-cli --test e2e_docs

# Run the online-move suites on a native logical-replication pair (`just pair-up` first).
test-online:
    eval "$({{ pair }} env --export)" && \
      cargo test --locked -p rustdrive-postgres --test logical_move && \
      cargo test --locked -p rustdrive --test tenant_move_online

# Everything a pull request must pass locally: the checks, the workspace and ReBAC tests, the OpenAPI document and the web app.
gate: check test test-rebac openapi-check web-test lint-ci

# --- API --------------------------------------------------------------------------------------

# Regenerate the committed OpenAPI document and the web app's API types.
openapi:
    RUSTDRIVE_UPDATE_OPENAPI=1 cargo test --locked -p rustdrive-http --test openapi committed_document_is_current
    cd web && npm run api:generate

# Fail if the committed OpenAPI document is out of date.
openapi-check:
    cargo test --locked -p rustdrive-http --test openapi committed_document_is_current

# Refresh the sqlx offline query cache (needs a migrated database at DATABASE_URL).
sqlx-prepare:
    cargo sqlx prepare --workspace

# --- run --------------------------------------------------------------------------------------

# Start the development stack (PostgreSQL, 4-node RustFS, Pyloros, Vault, Kubo, ClamAV) and wait until healthy.
stack-up:
    {{ compose }} up -d --wait

# Start the development stack with a single RustFS node (laptops). Do not switch from the cluster without `stack-reset`.
stack-up-single:
    {{ compose }} --profile single up -d --wait

# Show the development stack's containers.
stack-ps:
    {{ compose }} ps -a

# Follow one service's logs: `just stack-logs pyloros`.
stack-logs service:
    {{ compose }} logs -f {{ service }}

# Stop the development stack, keeping its data.
stack-down:
    {{ compose }} stop

# Remove the development stack AND its data volumes (asks first).
[confirm("Delete the dev stack's containers and data volumes?")]
stack-reset:
    {{ compose }} --profile cluster --profile single --profile conformance --profile web --profile ipfs-cluster --profile arweave down -v

# Apply the database migrations to the configured database.
migrate:
    cargo run --locked -p rustdrive -- migrate

# Run a node with the given roles: `just serve api,worker`. Logs follow RUST_LOG (e.g. `RUST_LOG=rustdrive=debug,info just serve`).
serve roles="api,worker":
    cargo run --locked -p rustdrive -- serve --role {{ roles }}

# Run the nodes the Playwright stack suite uses (api, worker, s3; hooks; sites) against the dev stack, in the background.
stack-serve:
    web/tests/stack/start-web.sh
    web/tests/stack/serve-rustdrive.sh

# Stop the nodes `stack-serve` started and wait while they drain (up to 30 s); their logs stay in .stack-state/.
stack-stop:
    #!/usr/bin/env bash
    pids=()
    for f in .stack-state/*.pid; do
      [ -e "$f" ] || continue
      pid="$(cat "$f")"
      kill "$pid" 2>/dev/null && pids+=("$pid")
      rm -f "$f"
    done
    for pid in "${pids[@]}"; do
      for _ in $(seq 40); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
    done

# Run the web app's dev server (Vite, hot reload).
web-dev: web-install
    cd web && npm run dev

# Run the `rustdrive` client: `just cli ls -l drive:/`.
cli *args:
    cargo run --locked -q -p rustdrive -- "$@"

# Run the terminal UI.
tui *args:
    cargo run --locked -q -p rustdrive --features tui -- tui "$@"

# Check readiness of a local node.
ready port="8080":
    curl -fsS localhost:{{ port }}/readyz && echo

# Scrape a local node's Prometheus metrics, filtered: `just metrics shard`.
metrics filter="":
    curl -fsS localhost:9464/metrics | grep -E '{{ filter }}' | grep -v '^#'

# --- online moves (phase 9) -------------------------------------------------------------------

# Start a native PostgreSQL publisher/subscriber pair in .pair/ for the logical-replication tests.
pair-up:
    {{ pair }} up

# Stop the native pair.
pair-down:
    {{ pair }} down

# --- maintenance ------------------------------------------------------------------------------

# Remove build outputs (Rust target/ and the web build).
clean:
    cargo clean
    rm -rf web/build web/.svelte-kit
