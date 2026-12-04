#!/usr/bin/env bash
# Starts a throwaway clamd for the adapter tests, with an EICAR-only signature database
# (crates/adapters/clamav/tests/clamd-db) instead of the ~170 MB official one: no freshclam, no
# network, ready in seconds. Arguments starting with "-" go to clamd, so the image's entrypoint
# skips its initial signature download and freshclam daemon.
#
#   scripts/start_test_clamd.sh <container name> <host port>
#
# Waits until clamd answers PING, then prints the address for RUSTDRIVE_TEST_CLAMD_ADDR.
set -euo pipefail

IMAGE="clamav/clamav:1.5.5-debian@sha256:5d5e5c417136d53eb326985c8cb7b39427e8cd70f1d8d1ab039622d80322e7cf"
# Deliberately small limits keep the over-limit tests small (the compose clamd accepts 1 GiB):
# the stream-limit test reads STREAM_MAX from RUSTDRIVE_TEST_CLAMD_STREAM_MAX_BYTES and the
# scan-limit test MAX_FILE from RUSTDRIVE_TEST_CLAMD_MAX_FILE_BYTES. AlertExceedsMax is on, as in
# compose, so a file over MaxFileSize is reported instead of passing as clean.
STREAM_MAX=100M
MAX_FILE=20M

[ $# -eq 2 ] || { echo "usage: $0 <container name> <host port>" >&2; exit 2; }
name=$1 port=$2
root=$(cd "$(dirname "$0")/.." && pwd)

# The entrypoint chowns the database directory, so it gets a writable copy.
db=$(mktemp -d)
cp "$root"/crates/adapters/clamav/tests/clamd-db/*.ndb "$db"/
chmod 755 "$db"
chmod 644 "$db"/*

docker run -d --name "$name" -p "127.0.0.1:$port:3310" -v "$db:/var/lib/clamav" \
  -e "CLAMD_CONF_StreamMaxLength=$STREAM_MAX" -e "CLAMD_CONF_MaxFileSize=$MAX_FILE" \
  -e CLAMD_CONF_AlertExceedsMax=yes "$IMAGE" --foreground >/dev/null

# Docker's port proxy accepts connections before clamd listens and then resets them, so any
# failure here (refused, reset, no reply) only means "not ready yet".
ping_clamd() {
  local reply=''
  exec 3<>"/dev/tcp/127.0.0.1/$port" 2>/dev/null || return 1
  printf 'zPING\0' >&3 2>/dev/null || true
  IFS= read -r -d '' -t 5 reply <&3 2>/dev/null || true
  exec 3<&- 3>&-
  [ "$reply" = "PONG" ]
}

for _ in $(seq 120); do
  if ping_clamd; then
    echo "127.0.0.1:$port"
    exit 0
  fi
  sleep 1
done
docker logs "$name" >&2
exit 1
