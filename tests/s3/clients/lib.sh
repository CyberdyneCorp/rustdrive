# shellcheck shell=bash
# Shared by the client smoke scripts: the sample tree and the checks. Sourced.
#
# Every script gets COMPAT_S3_URL, S3_KEY_ID and S3_SECRET (an access key), S3_BUCKET (a bucket
# the key may write) and CLIENT_WORK (an empty scratch directory), and works below a prefix of
# its own, so the clients never see each other's objects. The sourcing script sets `client`, its
# name in messages.

: "${client:?}" "${COMPAT_S3_URL:?}" "${S3_KEY_ID:?}" "${S3_SECRET:?}" "${S3_BUCKET:?}" "${CLIENT_WORK:?}"

# sample_tree DIR: a small file, a nested file, a file with a space and a 12 MiB file (above
# every client's multipart threshold as the scripts set it, so uploads use multipart).
sample_tree() {
  mkdir -p "$1/nested/deeper"
  printf 'hello from %s\n' "$client" > "$1/hello.txt"
  printf 'nested\n' > "$1/nested/deeper/file.txt"
  printf 'spaced\n' > "$1/with space.txt"
  dd if=/dev/urandom of="$1/large.bin" bs=1048576 count=12 2> /dev/null
}

# same_tree A B: both trees hold the same files with the same bytes.
same_tree() {
  diff -r "$1" "$2" > /dev/null || { echo "$client: trees $1 and $2 differ" >&2; diff -rq "$1" "$2" >&2; return 1; }
}

# expect_lines WHAT EXPECTED ACTUAL: the sorted lines match.
expect_lines() {
  local expected actual
  expected=$(printf '%s\n' "$2" | sort)
  actual=$(printf '%s\n' "$3" | sort)
  if [ "$expected" != "$actual" ]; then
    printf '%s: %s\n--- expected\n%s\n--- actual\n%s\n' "$client" "$1" "$expected" "$actual" >&2
    return 1
  fi
}

passed() {
  echo "$client smoke test passed"
}
