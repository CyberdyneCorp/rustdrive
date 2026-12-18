# Container image of the rustdrive binary (phase 7, decision S15). Build from the repository root:
#
#   docker build -f deploy/image/Dockerfile --target runtime -t rustdrive:dev .
#   docker build -f deploy/image/Dockerfile --target test-tools -t rustdrive-test-tools:dev .
#
# Stages:
#   chef        the rust image of rust-toolchain.toml's channel (helm.yml checks they match) plus
#               cargo-chef, a release binary pinned by version and SHA-256
#   planner     `cargo chef prepare`: the dependency recipe, which changes only with manifests
#   deps        `cargo chef cook`: every dependency of the binary, compiled into a layer. The
#               layer depends on the recipe alone, so helm.yml's GitHub cache (BuildKit exports
#               layers, never cache mounts) restores it when only workspace code changed
#   thumbnailer the thumbnail decoder (crates/adapters/thumbnails-wasmtime/guest), a
#               WebAssembly module with its own lock file, the same on every architecture
#   builder     the workspace on top of deps, with the decoder embedded: its build.rs fails
#               when RUSTDRIVE_THUMBNAIL_MODULE names no module, so no image ships without it
#   runtime     distroless cc, the binary only, non-root UID 65532; what the Helm chart runs
#   test-tools  runtime plus the test_issuer example, for the kind test cluster only
#
# Every FROM is pinned by tag and digest (scripts/check_image_pins.py). rust-toolchain.toml is
# not copied in (.dockerignore): it asks rustup for clippy and rustfmt, which a build does not
# need, and the image tag already fixes the toolchain.

FROM docker.io/library/rust:1.100.0-trixie@sha256:e84068000361bf3d4a5ba2b7647f62893528b1eb9f847d7a23b493f5ce8ea254 AS chef
WORKDIR /src
ENV CARGO_INCREMENTAL=0 \
    CARGO_TERM_COLOR=never \
    SQLX_OFFLINE=true
ARG TARGETARCH
# Checksums from the release's sha256.sum.
ARG CARGO_CHEF_VERSION=0.1.78
RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) arch=x86_64; sum=aca691abfbfbbe00d482e0ed2249eec3091b65e96a0ce92947fb5b254d48b16d ;; \
      arm64) arch=aarch64; sum=cd59b90fce5fa84c4189648fec33404ec5491791eebdb812df5e7fca8336408d ;; \
      *) echo "no cargo-chef checksum for architecture '$TARGETARCH'" >&2; exit 1 ;; \
    esac; \
    name="cargo-chef-$arch-unknown-linux-musl"; \
    curl -fsSL -o /tmp/chef.tar.xz \
      "https://github.com/LukeMathWalker/cargo-chef/releases/download/v$CARGO_CHEF_VERSION/$name.tar.xz"; \
    echo "$sum  /tmp/chef.tar.xz" | sha256sum -c -; \
    tar -xJf /tmp/chef.tar.xz -C /tmp; \
    install -m 0755 "/tmp/$name/cargo-chef" /usr/local/cargo/bin/cargo-chef; \
    rm -rf /tmp/chef.tar.xz "/tmp/$name"

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS deps
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --release --locked -p rustdrive --bin rustdrive --recipe-path recipe.json

FROM chef AS thumbnailer
RUN rustup target add wasm32-unknown-unknown
COPY crates/adapters/thumbnails-wasmtime/guest /thumbnailer
RUN cargo build --release --locked --target wasm32-unknown-unknown \
      --manifest-path /thumbnailer/Cargo.toml --target-dir /thumbnailer/target \
    && mkdir -p /out \
    && cp /thumbnailer/target/wasm32-unknown-unknown/release/rustdrive_thumbnailer.wasm /out/thumbnailer.wasm

FROM deps AS builder
COPY . .
COPY --from=thumbnailer /out/thumbnailer.wasm /thumbnailer/thumbnailer.wasm
ENV RUSTDRIVE_THUMBNAIL_MODULE=/thumbnailer/thumbnailer.wasm
RUN cargo build --release --locked -p rustdrive --bin rustdrive \
    && mkdir -p /out \
    && cp target/release/rustdrive /out/rustdrive

# The example's dev-dependencies get a cooked layer of their own, off the runtime path.
FROM deps AS test-tools-deps
RUN cargo chef cook --release --locked -p rustdrive --examples --recipe-path recipe.json

FROM test-tools-deps AS test-tools-builder
COPY . .
RUN cargo build --release --locked -p rustdrive --example test_issuer \
    && mkdir -p /out \
    && cp target/release/examples/test_issuer /out/test_issuer

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:46bae1955087b0be4992274c775bbc94896c664fad4a45c0ab0cbbb6d4cf47ea AS test-tools
COPY --from=builder /out/rustdrive /usr/local/bin/rustdrive
COPY --from=test-tools-builder /out/test_issuer /usr/local/bin/test_issuer
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/rustdrive"]

# Last, so a build without --target produces the runtime image.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:46bae1955087b0be4992274c775bbc94896c664fad4a45c0ab0cbbb6d4cf47ea AS runtime
LABEL org.opencontainers.image.title="rustdrive" \
      org.opencontainers.image.description="Self-hosted file backend" \
      org.opencontainers.image.source="https://github.com/CyberdyneCorp/rustdrive"
COPY --from=builder /out/rustdrive /usr/local/bin/rustdrive
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/rustdrive"]
