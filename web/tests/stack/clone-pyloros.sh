#!/usr/bin/env bash
# Clones the Pyloros commit that deploy/pyloros/build-image.sh pins (its TAG, COMMIT and REPO are
# the only copy of the pin) into DEST, for the stack job in .github/workflows/web.yml:
#
#   web/tests/stack/clone-pyloros.sh DEST
#   PYLOROS_REPO=file://DEST deploy/pyloros/build-image.sh   # the image, from this checkout
#   cargo install --locked --path DEST/cli                   # cyberauth, from the same checkout
#
# The repository is private. PYLOROS_READ_TOKEN, when set, reaches only this script's git
# commands, as an HTTP header in their environment: it is not written to DEST/.git/config or the
# remote URL, so the image build and `cargo install` that read DEST never see it.
#
#   PYLOROS_UPSTREAM  clone from here instead of build-image.sh's REPO (tests)
set -euo pipefail

dest="${1:?usage: clone-pyloros.sh DEST}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
pin="$root/deploy/pyloros/build-image.sh"

# Prints the value of NAME="value" or NAME="${VAR:-value}" in build-image.sh.
pinned() {
  local value
  value="$(sed -n -E "s/^$1=\"(\\\$\\{[A-Z_]+:-)?([^\"}]+)\\}?\"$/\\2/p" "$pin")"
  if [ -z "$value" ]; then
    echo "clone-pyloros.sh: no $1 in $pin" >&2
    exit 1
  fi
  printf '%s\n' "$value"
}

tag="$(pinned TAG)"
commit="$(pinned COMMIT)"
upstream="${PYLOROS_UPSTREAM:-$(pinned REPO)}"

if [ -n "${PYLOROS_READ_TOKEN:-}" ]; then
  credentials="$(printf 'x-access-token:%s' "$PYLOROS_READ_TOKEN" | base64 | tr -d '\n')"
  if [ -n "${GITHUB_ACTIONS:-}" ]; then echo "::add-mask::$credentials"; fi
  export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=http.extraheader
  export GIT_CONFIG_VALUE_0="AUTHORIZATION: basic $credentials"
fi

git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$tag" "$upstream" "$dest"
actual="$(git -C "$dest" rev-parse HEAD)"
if [ "$actual" != "$commit" ]; then
  echo "clone-pyloros.sh: tag $tag points at $actual, expected $commit" >&2
  exit 1
fi
echo "cloned Pyloros $tag ($commit) into $dest"
