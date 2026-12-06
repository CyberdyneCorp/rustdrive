#!/usr/bin/env bash
# aws-cli against the S3 endpoint: upload a tree (the large file in multipart), list it, read
# metadata and a range, download and compare, sync, move, delete. Run by tests/s3/run.sh; see
# lib.sh for the environment. AWS (default `aws`) names the program.
set -euo pipefail

client=aws-cli
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/s3/clients/lib.sh
. "$here/lib.sh"
aws_bin=${AWS:-aws}

# No local profile applies; 5 MiB parts make the 12 MiB file a three-part upload.
export AWS_ACCESS_KEY_ID=$S3_KEY_ID AWS_SECRET_ACCESS_KEY=$S3_SECRET AWS_DEFAULT_REGION=us-east-1
export AWS_SHARED_CREDENTIALS_FILE=/dev/null AWS_CONFIG_FILE=$CLIENT_WORK/aws-config
printf '[default]\ns3 =\n  multipart_threshold = 5MB\n  multipart_chunksize = 5MB\n' > "$AWS_CONFIG_FILE"
aws() { command "$aws_bin" --endpoint-url "$COMPAT_S3_URL" "$@"; }

base="s3://$S3_BUCKET/aws-cli"
sample_tree "$CLIENT_WORK/up"
aws s3 cp --recursive --only-show-errors "$CLIENT_WORK/up" "$base/tree"

expect_lines "recursive listing" \
  "$(printf 'aws-cli/tree/%s\n' hello.txt large.bin nested/deeper/file.txt 'with space.txt')" \
  "$(aws s3api list-objects-v2 --bucket "$S3_BUCKET" --prefix aws-cli/ --query 'Contents[].Key' --output text | tr '\t' '\n')"
expect_lines "folder listing" "PRE nested/" \
  "$(aws s3 ls "$base/tree/" | awk '$1 == "PRE" { print $1, $2 }')"

size=$(aws s3api head-object --bucket "$S3_BUCKET" --key aws-cli/tree/large.bin --query ContentLength --output text)
[ "$size" = 12582912 ] || { echo "aws-cli: large.bin is $size bytes" >&2; exit 1; }
aws s3api get-object --bucket "$S3_BUCKET" --key aws-cli/tree/large.bin --range bytes=5242870-5242889 \
  "$CLIENT_WORK/range" > /dev/null
dd if="$CLIENT_WORK/up/large.bin" bs=1 skip=5242870 count=20 2> /dev/null | cmp - "$CLIENT_WORK/range"

aws s3 cp --recursive --only-show-errors "$base/tree" "$CLIENT_WORK/down"
same_tree "$CLIENT_WORK/up" "$CLIENT_WORK/down"

# sync uploads only what changed: one new file.
printf 'added\n' > "$CLIENT_WORK/up/added.txt"
synced=$(aws s3 sync --no-progress "$CLIENT_WORK/up" "$base/tree" | grep -c '^upload:')
[ "$synced" = 1 ] || { echo "aws-cli: sync uploaded $synced files, expected 1" >&2; exit 1; }

aws s3 mv --only-show-errors "$base/tree/hello.txt" "$base/moved/hello.txt"
aws s3 cp --only-show-errors "$base/moved/hello.txt" "$CLIENT_WORK/hello.txt"
cmp "$CLIENT_WORK/up/hello.txt" "$CLIENT_WORK/hello.txt"

aws s3 rm --recursive --only-show-errors "$base/"
# shellcheck disable=SC2016 # a JMESPath literal, not a shell expansion
left=$(aws s3api list-objects-v2 --bucket "$S3_BUCKET" --prefix aws-cli/tree/ --query 'length(Contents || `[]`)' --output text)
[ "$left" = 0 ] || { echo "aws-cli: $left objects left after rm" >&2; exit 1; }
passed
