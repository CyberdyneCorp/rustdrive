# Container image of the rustdrive binary (phase 7, decision S15). Build from the repository root:
#
#   docker build -f deploy/image/Dockerfile --target runtime -t rustdrive:dev .
#   docker build -f deploy/image/Dockerfile --target test-tools -t rustdrive-test-tools:dev .
#
# Stages:
#   builder     the rust image of rust-toolchain.toml's channel (helm.yml checks they match)
#   runtime     distroless cc, the binary only, non-root UID 65532; what the Helm chart runs
#   test-tools  runtime plus the test_issuer example, for the kind test cluster only
#
# Every FROM is pinned by tag and digest (scripts/check_image_pins.py). rust-toolchain.toml is
# not copied in (.dockerignore): it asks rustup for clippy and rustfmt, which a build does not
# need, and the image tag already fixes the toolchain.

FROM docker.io/library/rust:1.100.0-trixie@sha256:e84068000361bf3d4a5ba2b7647f62893528b1eb9f847d7a23b493f5ce8ea254 AS builder
WORKDIR /src
ENV CARGO_INCREMENTAL=0 \
    CARGO_TERM_COLOR=never \
    SQLX_OFFLINE=true
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p rustdrive --bin rustdrive \
    && mkdir -p /out \
    && cp target/release/rustdrive /out/rustdrive

FROM builder AS test-tools-builder
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p rustdrive --example test_issuer \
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
