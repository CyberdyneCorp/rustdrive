#!/usr/bin/env bash
# S3 client compatibility (phase-4a task 2.9): serves a node with tests/s3/serve.sh, creates
# access keys through the REST API and runs the curated ceph/s3-tests subset and the aws-cli,
# rclone and mc smoke scripts against `--role s3`.
#
#   tests/s3/run.sh [s3-tests] [aws-cli] [rclone] [mc]      (default: all four)
#
# s3-tests needs S3TESTS_DIR (and S3TESTS_PYTHON, see s3-tests.sh); the clients need AWS, RCLONE
# and MC, or `aws`, `rclone` and `mc` on the PATH. See serve.sh for the server's variables.
# The s3-tests main user is an admin (its buckets are aliases it creates); the clients use a
# member's key on the member's personal drive (bucket `personal`).
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/s3/serve.sh
. "$here/serve.sh"
suites=("$@")
[ ${#suites[@]} -gt 0 ] || suites=(s3-tests aws-cli rclone mc)
for suite in "${suites[@]}"; do
  case $suite in
    s3-tests | aws-cli | rclone | mc) ;;
    *) echo "unknown suite $suite (s3-tests, aws-cli, rclone, mc)" >&2; exit 2 ;;
  esac
done

compat_serve
read -r main_id main_secret < <(compat_credential "$RUSTDRIVE_ADMIN_TOKEN" s3 s3-tests-main)
read -r member_id member_secret < <(compat_credential "$RUSTDRIVE_TOKEN" s3 compat-member)

for suite in "${suites[@]}"; do
  echo "=== $suite"
  if [ "$suite" = s3-tests ]; then
    mkdir -p "$compat_work/s3-tests"
    S3_MAIN_ID=$main_id S3_MAIN_SECRET=$main_secret S3_ALT_ID=$member_id \
      S3_ALT_SECRET=$member_secret S3TESTS_WORK="$compat_work/s3-tests" "$here/s3-tests.sh"
  else
    mkdir -p "$compat_work/$suite"
    S3_KEY_ID=$member_id S3_SECRET=$member_secret S3_BUCKET=personal \
      CLIENT_WORK="$compat_work/$suite" "$here/clients/$suite.sh"
  fi
done
echo "s3 compatibility passed: ${suites[*]}"
