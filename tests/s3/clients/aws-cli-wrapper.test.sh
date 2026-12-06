#!/usr/bin/env bash
# Regression check for aws-cli.sh's aws() wrapper: with AWS unset it must run the `aws` program
# on PATH, not call itself (a function named aws shadows the program it wraps; the old wrapper
# recursed until killed, hence the timeout).
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

mkdir "$work/bin" "$work/client"
cat > "$work/bin/aws" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$*" > "$STUB_CALLS"
exit 1
STUB
chmod +x "$work/bin/aws"

status=0
timeout 30 env -u AWS PATH="$work/bin:$PATH" STUB_CALLS="$work/calls" \
  COMPAT_S3_URL=http://127.0.0.1:1 S3_KEY_ID=k S3_SECRET=s S3_BUCKET=b CLIENT_WORK="$work/client" \
  bash "$here/aws-cli.sh" > /dev/null 2>&1 || status=$?

[ "$status" -ne 0 ] || { echo "aws-cli.sh succeeded against a failing aws stub" >&2; exit 1; }
grep -q -- '--endpoint-url http://127.0.0.1:1 s3 cp' "$work/calls" 2> /dev/null || {
  echo "aws() did not run the aws program on PATH" >&2
  exit 1
}
echo "aws-cli wrapper check passed"
