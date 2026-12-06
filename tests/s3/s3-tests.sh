#!/usr/bin/env bash
# The curated ceph/s3-tests subset (tests/s3/s3-tests.txt) against a running S3 endpoint; run by
# tests/s3/run.sh. Tests left out are in tests/s3/EXCLUDED.md with the reason.
#
# Needs: S3TESTS_DIR (a checkout of ceph/s3-tests at the commit pinned in compat.yml, with its
# requirements installed for S3TESTS_PYTHON, default python3), COMPAT_S3_URL, the main
# credential S3_MAIN_ID/S3_MAIN_SECRET (an admin's key), S3_ALT_ID/S3_ALT_SECRET (another user's
# key), RUSTDRIVE_URL and RUSTDRIVE_ADMIN_TOKEN (the main user's token, for the bucket plugin),
# and a scratch directory in S3TESTS_WORK. S3TESTS_LIST names another list (to try new tests);
# S3TESTS_REPORT, where the JUnit report goes (default: in S3TESTS_WORK).
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
: "${S3TESTS_DIR:?set S3TESTS_DIR to a ceph/s3-tests checkout}" "${S3TESTS_WORK:?}"
python=${S3TESTS_PYTHON:-python3}
host_port=${COMPAT_S3_URL#http://}

# s3-tests reads every section below; the IAM ones are never used by the curated tests.
user() {
  printf '[%s]\naccess_key = %s\nsecret_key = %s\ndisplay_name = %s\nuser_id = %s\nemail = %s@example.com\n' \
    "$1" "$2" "$3" "$4" "$4" "$4"
}
{
  printf '[DEFAULT]\nhost = %s\nport = %s\nis_secure = False\nssl_verify = False\n' \
    "${host_port%:*}" "${host_port##*:}"
  # Bucket names are aliases: [a-z0-9-] only.
  printf '[fixtures]\nbucket prefix = s3t-{random}-\n'
  user "s3 main" "$S3_MAIN_ID" "$S3_MAIN_SECRET" main
  user "s3 alt" "$S3_ALT_ID" "$S3_ALT_SECRET" alt
  user "s3 tenant" "$S3_ALT_ID" "$S3_ALT_SECRET" tenant
  printf 'tenant = rustdrive\n'
  for section in iam "iam root" "iam alt root"; do
    user "$section" "$S3_MAIN_ID" "$S3_MAIN_SECRET" iam
  done
} > "$S3TESTS_WORK/s3tests.conf"

# One test ID per line; blank lines and comments are skipped.
tests=()
while read -r test; do tests+=("$test"); done < <(sed -e 's/#.*//' -e '/^[[:space:]]*$/d' "${S3TESTS_LIST:-$here/s3-tests.txt}")
echo "running ${#tests[@]} s3-tests"
cd "$S3TESTS_DIR"
# Rustdrive's region (s3.region); no local AWS profile may change it.
export AWS_DEFAULT_REGION=us-east-1 AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null
report=${S3TESTS_REPORT:-$S3TESTS_WORK/s3-tests.xml}
S3TEST_CONF="$S3TESTS_WORK/s3tests.conf" PYTHONPATH="$here" \
  "$python" -m pytest -p s3tests_rustdrive -q -o cache_dir="$S3TESTS_WORK/pytest-cache" \
  --junitxml="$report" "${tests[@]/#/s3tests/functional/test_s3.py::}"

# pytest passes a run whose tests were skipped (a missing config section, a feature probe) or
# not collected; a curated test must have run and passed.
"$python" -I - "$report" "${#tests[@]}" <<'PY'
import sys
import xml.etree.ElementTree as ElementTree

report, expected = sys.argv[1], int(sys.argv[2])
root = ElementTree.parse(report).getroot()
suite = root if root.tag == "testsuite" else root.find("testsuite")
counts = {k: int(suite.get(k, 0)) for k in ("tests", "skipped", "failures", "errors")}
passed = counts["tests"] - counts["skipped"] - counts["failures"] - counts["errors"]
print(f"s3-tests: {passed}/{expected} passed ({counts})")
if counts["tests"] != expected or passed != expected:
    sys.exit(f"s3-tests: expected {expected} tests to run and pass")
PY
