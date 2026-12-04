# shellcheck shell=bash
# Shared by the smoke scripts: runs the examples of an API document and checks their output, so
# the documented commands are exactly the ones tested. Source it; needs bash and awk.
#
# A document marks an example with <!-- smoke:NAME:begin --> and <!-- smoke:NAME:end -->, and
# its expected output with <!-- smoke:NAME-output:begin --> and <!-- smoke:NAME-output:end -->.
# Only the lines inside ``` fences between the markers count; prose between blocks is skipped.

# smoke_block DOC NAME: the fenced code between NAME's markers in DOC.
smoke_block() {
  awk -v begin="<!-- smoke:$2:begin -->" -v end="<!-- smoke:$2:end -->" '
    $0 == begin { inside = 1; next }
    $0 == end { inside = 0; next }
    inside && /^```/ { fenced = !fenced; next }
    inside && fenced { print }
  ' "$1"
}

# smoke_run_example DOC NAME: runs NAME's example in a scratch directory with bash -euo pipefail
# and fails unless it prints exactly the NAME-output block.
smoke_run_example() {
  local doc=$1 name=$2 example expected output scratch
  example=$(smoke_block "$doc" "$name")
  expected=$(smoke_block "$doc" "$name-output")
  if [ -z "$example" ] || [ -z "$expected" ]; then
    echo "no '$name' example or output in $doc" >&2
    return 1
  fi
  scratch=$(mktemp -d)
  output=$(cd "$scratch" && bash -euo pipefail -c "$example") || {
    rm -rf "$scratch"
    echo "the '$name' example of $doc failed" >&2
    return 1
  }
  rm -rf "$scratch"
  if [ "$output" != "$expected" ]; then
    printf 'the %s example printed:\n%s\nexpected (from %s):\n%s\n' "$name" "$output" "$doc" "$expected" >&2
    return 1
  fi
}

# smoke_status EXPECTED CURL-ARGS... URL: fails unless the request answers EXPECTED. Only the URL
# is printed on failure, never the headers (they hold the token).
smoke_status() {
  local expected=$1 status
  shift
  status=$(curl -sS -o /dev/null -w '%{http_code}' "$@")
  if [ "$status" != "$expected" ]; then
    echo "${!#} answered $status, expected $expected" >&2
    return 1
  fi
}
