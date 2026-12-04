#!/usr/bin/env bash
# Builds the Pyloros image used by deploy/compose.yaml from the pinned commit of tag v0.1.0.
# The repository is private: this needs GitHub access (git credentials or `gh auth login`).
set -euo pipefail

REPO="${PYLOROS_REPO:-https://github.com/CyberdyneCorp/pyloros.git}"
TAG="v0.1.0"
COMMIT="7b0b5ffa29352d2f4fa98391933fec0d6a111006"
IMAGE="ghcr.io/cyberdynecorp/pyloros:0.1.0"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

git clone --quiet --depth 1 --branch "$TAG" "$REPO" "$work/pyloros"
actual="$(git -C "$work/pyloros" rev-parse HEAD)"
if [ "$actual" != "$COMMIT" ]; then
  echo "build-image.sh: tag $TAG points at $actual, expected $COMMIT; refusing to build" >&2
  exit 1
fi
docker build --tag "$IMAGE" "$work/pyloros"
echo "built $IMAGE from $TAG ($COMMIT)"
