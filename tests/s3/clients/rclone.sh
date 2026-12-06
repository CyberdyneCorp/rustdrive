#!/usr/bin/env bash
# rclone against the S3 endpoint as the `Other` provider (it lists with ListObjects version 1):
# copy a tree up (the large file in multipart), list it, check it by download, server-side move,
# copy it back down, sync a deletion, purge. Run by tests/s3/run.sh; see lib.sh for the
# environment. RCLONE (default `rclone`) names the program.
set -euo pipefail

client=rclone
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/s3/clients/lib.sh
. "$here/lib.sh"
rclone_bin=${RCLONE:-rclone}

# The remote `rd`, from the environment only; buckets are not rclone's to create.
export RCLONE_CONFIG=/dev/null RCLONE_CONFIG_RD_TYPE=s3 RCLONE_CONFIG_RD_PROVIDER=Other
export RCLONE_CONFIG_RD_ENDPOINT=$COMPAT_S3_URL RCLONE_CONFIG_RD_REGION=us-east-1
export RCLONE_CONFIG_RD_ACCESS_KEY_ID=$S3_KEY_ID RCLONE_CONFIG_RD_SECRET_ACCESS_KEY=$S3_SECRET
export RCLONE_CONFIG_RD_FORCE_PATH_STYLE=true RCLONE_S3_NO_CHECK_BUCKET=true
export RCLONE_S3_UPLOAD_CUTOFF=5M RCLONE_S3_CHUNK_SIZE=5M
rc() { "$rclone_bin" --retries 1 --low-level-retries 1 "$@"; }

base="rd:$S3_BUCKET/rclone"
sample_tree "$CLIENT_WORK/up"
rc copy "$CLIENT_WORK/up" "$base/tree"

expect_lines "recursive listing" \
  "$(printf '%s\n' hello.txt large.bin nested/deeper/file.txt 'with space.txt')" \
  "$(rc lsf -R --files-only "$base/tree")"
expect_lines "folder listing" "$(printf '%s\n' hello.txt large.bin nested/ 'with space.txt')" \
  "$(rc lsf "$base/tree")"
size=$(rc size --json "$base/tree" | jq .bytes)
expected=$(find "$CLIENT_WORK/up" -type f -exec cat {} + | wc -c | tr -d ' ')
[ "$size" = "$expected" ] || { echo "rclone: size $size, expected $expected" >&2; exit 1; }

# The ETag is not an MD5 (decision C10), so content is compared by download.
rc check --download "$CLIENT_WORK/up" "$base/tree"
rc moveto "$base/tree/hello.txt" "$base/tree/renamed.txt"
mv "$CLIENT_WORK/up/hello.txt" "$CLIENT_WORK/up/renamed.txt"
rc copy "$base/tree" "$CLIENT_WORK/down"
same_tree "$CLIENT_WORK/up" "$CLIENT_WORK/down"

rm "$CLIENT_WORK/up/with space.txt"
rc sync "$CLIENT_WORK/up" "$base/tree"
expect_lines "after sync" "$(printf '%s\n' renamed.txt large.bin nested/deeper/file.txt)" \
  "$(rc lsf -R --files-only "$base/tree")"

rc purge "$base"
left=$(rc lsf -R --files-only "rd:$S3_BUCKET/rclone" 2> /dev/null | wc -l | tr -d ' ')
[ "$left" = 0 ] || { echo "rclone: $left files left after purge" >&2; exit 1; }
passed
