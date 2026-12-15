#!/usr/bin/env bash
# Storage quota refusals through real S3 clients (quotas task 4.6): serves a node with
# tests/s3/serve.sh, caps the member at 1 KiB through the tenant admin API, and checks that
# aws-cli and boto3 get `403 QuotaExceeded` for a PutObject past the cap, in a single attempt
# (S3 clients retry 5xx, so a quota refusal must not be one), and that nothing is stored. The
# cap is removed at the end and the same upload then succeeds. Multipart parts, copies and
# completions are covered by crates/interfaces/s3/tests/write.rs.
#
#   tests/s3/quota.sh
#
# AWS names aws-cli (default `aws`), S3TESTS_PYTHON a Python with boto3 (default `python3`;
# the compat job's venv has both, pinned in tests/s3/requirements.txt). See serve.sh for the
# server's variables. A fresh organization each run, so the other suites never see the cap.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/s3/serve.sh
. "$here/serve.sh"
aws_bin=${AWS:-aws}
python=${S3TESTS_PYTHON:-python3}

fail() {
  echo "s3 quota: $*" >&2
  exit 1
}

compat_serve
read -r key_id secret < <(compat_credential "$RUSTDRIVE_TOKEN" s3 compat-quota)
subject=$(compat_subject "$RUSTDRIVE_TOKEN")
work=$compat_work/quota
mkdir -p "$work"

export AWS_ACCESS_KEY_ID=$key_id AWS_SECRET_ACCESS_KEY=$secret AWS_DEFAULT_REGION=us-east-1
export AWS_SHARED_CREDENTIALS_FILE=/dev/null AWS_CONFIG_FILE=$work/aws-config
printf '[default]\nretry_mode = standard\nmax_attempts = 3\n' > "$AWS_CONFIG_FILE"
aws() { command "$aws_bin" --endpoint-url "$COMPAT_S3_URL" "$@"; }

head -c 100 /dev/urandom > "$work/small.bin"
head -c 4096 /dev/urandom > "$work/big.bin"
aws s3 cp --only-show-errors "$work/small.bin" s3://personal/quota/small.bin

compat_cap "$subject" 1024
usage=$(curl -fsS -H "Authorization: Bearer $RUSTDRIVE_TOKEN" "$RUSTDRIVE_URL/v1/usage")
[ "$(jq -r '"\(.caller.usedBytes) \(.caller.capBytes) \(.enforced)"' <<< "$usage")" = "100 1024 true" ] ||
  fail "GET /v1/usage after the cap: $usage"

# aws-cli: the refusal, its code and status, and one PutObject request on the wire.
if aws --debug s3 cp "$work/big.bin" s3://personal/quota/big.bin 2> "$work/aws.log"; then
  fail "aws-cli stored 4 KiB past a 1 KiB cap"
fi
grep -q QuotaExceeded "$work/aws.log" || { tail -n 40 "$work/aws.log" >&2; fail "aws-cli: no QuotaExceeded"; }
grep -Eq '"PUT [^"]*/quota/big\.bin[^"]*" 403' "$work/aws.log" || fail "aws-cli: the refusal is not a 403"
# botocore logs every attempt (retries included) as one "Sending http request".
attempts=$(grep -c 'Sending http request: .*method=PUT.*/quota/big\.bin' "$work/aws.log" || true)
[ "$attempts" = 1 ] || fail "aws-cli sent PutObject $attempts times"
if aws s3api head-object --bucket personal --key quota/big.bin > /dev/null 2>&1; then
  fail "the refused object exists"
fi

# boto3, with the standard retry mode: one attempt, 403 QuotaExceeded.
"$python" - "$COMPAT_S3_URL" << 'PY'
import sys

import boto3
from botocore.config import Config
from botocore.exceptions import ClientError

s3 = boto3.client(
    "s3",
    endpoint_url=sys.argv[1],
    config=Config(retries={"mode": "standard", "max_attempts": 3}),
)
sent = []
s3.meta.events.register("before-send.s3.PutObject", lambda request, **_: sent.append(request.url))
try:
    s3.put_object(Bucket="personal", Key="quota/boto3.bin", Body=b"x" * 4096)
except ClientError as e:
    status = e.response["ResponseMetadata"]["HTTPStatusCode"]
    code = e.response["Error"]["Code"]
    if (status, code, len(sent)) != (403, "QuotaExceeded", 1):
        sys.exit(f"boto3: got {status} {code} after {len(sent)} attempts")
else:
    sys.exit("boto3 stored 4 KiB past a 1 KiB cap")
PY

# Without the cap the same upload succeeds.
compat_cap "$subject"
aws s3 cp --only-show-errors "$work/big.bin" s3://personal/quota/big.bin
aws s3 rm --recursive --only-show-errors s3://personal/quota/
echo "s3 quota refusals passed"
