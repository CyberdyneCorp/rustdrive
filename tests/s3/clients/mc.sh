#!/usr/bin/env bash
# The MinIO client against the S3 endpoint: copy a tree up (the large file in multipart), list,
# stat, cat, mirror back down, move, remove. Run by tests/s3/run.sh; see lib.sh for the
# environment. MC (default `mc`) names the program; the community build's `mcli` works too.
set -euo pipefail

client=mc
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/s3/clients/lib.sh
. "$here/lib.sh"
mc_bin=${MC:-mc}
mc() { "$mc_bin" --config-dir "$CLIENT_WORK/mc-config" --quiet --no-color "$@"; }

mc alias set rd "$COMPAT_S3_URL" "$S3_KEY_ID" "$S3_SECRET" --api S3v4 --path on > /dev/null
base="rd/$S3_BUCKET/mc"
sample_tree "$CLIENT_WORK/up"
mc cp --recursive "$CLIENT_WORK/up/" "$base/tree/" > /dev/null

expect_lines "recursive listing" \
  "$(printf '%s\n' hello.txt large.bin nested/deeper/file.txt 'with space.txt')" \
  "$(mc ls --recursive --json "$base/tree/" | jq -r .key)"
expect_lines "folder listing" "$(printf '%s\n' hello.txt large.bin nested/ 'with space.txt')" \
  "$(mc ls --json "$base/tree/" | jq -r .key)"
size=$(mc stat --json "$base/tree/large.bin" | jq .size)
[ "$size" = 12582912 ] || { echo "mc: large.bin is $size bytes" >&2; exit 1; }
[ "$(mc cat "$base/tree/hello.txt")" = "hello from mc" ] || { echo "mc: cat differs" >&2; exit 1; }

mc mirror "$base/tree" "$CLIENT_WORK/down" > /dev/null
same_tree "$CLIENT_WORK/up" "$CLIENT_WORK/down"

mc mv "$base/tree/hello.txt" "$base/moved/hello.txt" > /dev/null
mc cat "$base/moved/hello.txt" | cmp - "$CLIENT_WORK/up/hello.txt"

mc rm --recursive --force "$base/" > /dev/null
left=$(mc ls --recursive --json "$base/" | jq -r 'select(.type == "file") | .key' | wc -l | tr -d ' ')
[ "$left" = 0 ] || { echo "mc: $left objects left after rm" >&2; exit 1; }
passed
