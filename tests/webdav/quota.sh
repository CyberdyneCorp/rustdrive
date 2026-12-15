#!/usr/bin/env bash
# Storage quotas over WebDAV with curl (quotas task 4.5): serves a node with tests/s3/serve.sh,
# caps the member through the tenant admin API and checks the RFC 4331 properties on PROPFIND,
# a `507` with a plain-text reason for a PUT past the cap (nothing stored), and that a MOVE
# still works at the cap. The cap is removed at the end: the available bytes disappear and the
# same PUT succeeds. COPY past a limit is covered by crates/interfaces/webdav/tests/quota.rs.
#
#   tests/webdav/quota.sh
#
# See tests/s3/serve.sh for the server's variables. A fresh organization each run, so litmus
# never sees the cap.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/s3/serve.sh
. "$here/../s3/serve.sh"

fail() {
  echo "webdav quota: $*" >&2
  exit 1
}

compat_serve
read -r user password < <(compat_credential "$RUSTDRIVE_TOKEN" webdav compat-quota)
subject=$(compat_subject "$RUSTDRIVE_TOKEN")
work=$compat_work/quota
mkdir -p "$work"
base="$COMPAT_DAV_URL/dav/personal"

# dav OUT METHOD PATH [CURL ARGS...]: the status; the body goes to OUT, the headers to OUT.h.
dav() {
  local out=$1 method=$2 path=$3
  shift 3
  curl -sS -u "$user:$password" -X "$method" -o "$out" -D "$out.h" -w '%{http_code}' \
    "$@" "$base/$path"
}

# quota_prop NAME: the value of DAV:quota-NAME-bytes on the drive's root, empty when absent.
quota_prop() {
  local status
  status=$(dav "$work/props.xml" PROPFIND "" -H "Depth: 0" -H "Content-Type: application/xml" \
    --data-binary '<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:quota-used-bytes/><D:quota-available-bytes/></D:prop></D:propfind>')
  [ "$status" = 207 ] || fail "PROPFIND answered $status"
  { grep -o "quota-$1-bytes>[0-9]*<" "$work/props.xml" || true; } | head -n 1 | tr -dc 0-9
}

head -c 100 /dev/urandom > "$work/small.bin"
head -c 4096 /dev/urandom > "$work/big.bin"
status=$(dav "$work/out" PUT small.bin --data-binary @"$work/small.bin")
[ "$status" = 201 ] || fail "PUT small.bin answered $status"

# At the cap: 100 of 100 bytes used.
compat_cap "$subject" 100
[ "$(quota_prop used)" = 100 ] || fail "quota-used-bytes: $(cat "$work/props.xml")"
[ "$(quota_prop available)" = 0 ] || fail "quota-available-bytes: $(cat "$work/props.xml")"

status=$(dav "$work/refused" PUT big.bin --data-binary @"$work/big.bin")
[ "$status" = 507 ] || fail "PUT past the cap answered $status: $(cat "$work/refused")"
grep -qi '^content-type: text/plain' "$work/refused.h" || fail "the 507 is not text/plain"
[ -s "$work/refused" ] || fail "the 507 has no reason"
status=$(dav "$work/out" GET big.bin)
[ "$status" = 404 ] || fail "the refused file answers $status"

# Moving adds no bytes.
status=$(dav "$work/out" MOVE small.bin -H "Destination: $base/moved.bin")
[ "$status" = 201 ] || fail "MOVE at the cap answered $status"

# Without the cap (and no organization limit) there are no available bytes, and the PUT works.
compat_cap "$subject"
[ -z "$(quota_prop available)" ] || fail "available bytes without a limit: $(cat "$work/props.xml")"
[ "$(quota_prop used)" = 100 ] || fail "quota-used-bytes: $(cat "$work/props.xml")"
status=$(dav "$work/out" PUT big.bin --data-binary @"$work/big.bin")
[ "$status" = 201 ] || fail "PUT after removing the cap answered $status"
echo "webdav quota passed"
