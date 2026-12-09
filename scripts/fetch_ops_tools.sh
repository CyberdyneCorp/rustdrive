#!/usr/bin/env bash
# Downloads the pinned operations tools (k6, kind, kubectl, Helm, helm-unittest, promtool) into
# .compat/ (phase 7, decision S20). Pins: deploy/ops-tools.env.
#
# Usage: scripts/fetch_ops_tools.sh [TOOL ...]   (default: every tool in OPS_TOOLS)
#
# Each download is checked against its pinned SHA-256 before anything is extracted; a mismatch
# deletes the download and fails. Installed tools are kept and skipped on the next run, so a
# second run downloads nothing. Layout under OPS_TOOLS_DIR (default .compat):
#   tools/<name>-<version>/<bin>    each tool, with a symlink in tools/bin/ (put it on PATH)
#   helm-plugins/unittest/          helm-unittest (run Helm with HELM_PLUGINS=.compat/helm-plugins)
#   downloads/                      the verified downloads
#
# Environment overrides: OPS_TOOLS_ENV_FILE (pins file), OPS_TOOLS_DIR, OPS_TOOLS_PLATFORM
# (linux-amd64 or darwin-arm64; detected by default; give another platform its own
# OPS_TOOLS_DIR, since install directories are not per platform), and any OPS_* pin (a variable
# already set in the environment wins over the pins file).
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
PINS=${OPS_TOOLS_ENV_FILE:-$ROOT/deploy/ops-tools.env}
DIR=${OPS_TOOLS_DIR:-$ROOT/.compat}
STAMP=.ops-tools-sha256
STAGING=""

log() { echo "fetch_ops_tools: $*" >&2; }
die() {
  log "error: $*"
  exit 1
}
cleanup() { [[ -z $STAGING ]] || rm -rf "$STAGING"; }
trap cleanup EXIT

# Reads KEY=VALUE lines; a variable already set in the environment keeps its value.
load_pins() {
  local line key
  [[ -f $PINS ]] || die "pins file $PINS not found"
  while IFS= read -r line || [[ -n $line ]]; do
    [[ $line =~ ^[[:space:]]*(#|$) ]] && continue
    [[ $line =~ ^(OPS_[A-Z0-9_]+)=(.*)$ ]] || die "malformed line in $PINS: $line"
    key=${BASH_REMATCH[1]}
    [[ -n ${!key+x} ]] || printf -v "$key" '%s' "${BASH_REMATCH[2]}"
  done <"$PINS"
}

detect_platform() {
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) echo linux-amd64 ;;
    Darwin-arm64) echo darwin-arm64 ;;
    *) die "no pins for $(uname -s)-$(uname -m); set OPS_TOOLS_PLATFORM to a pinned platform" ;;
  esac
}

upper_key() { echo "$1" | tr 'a-z-' 'A-Z_'; }

# pin TOOL FIELD: the value of OPS_<TOOL>_<FIELD>, or a failure naming the missing variable.
pin() {
  local var
  var="OPS_$(upper_key "$1")_$2"
  [[ -n ${!var:-} ]] || die "$var is not pinned in $PINS"
  echo "${!var}"
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# download TOOL URL SHA: leaves the verified file at $ARCHIVE. A cached file is reused when its
# checksum still matches; a fresh download is checked before it replaces anything.
download() {
  local tool=$1 url=$2 sha=$3 actual
  ARCHIVE="$DIR/downloads/$(basename "$url")"
  if [[ -f $ARCHIVE && "$(sha256_of "$ARCHIVE")" == "$sha" ]]; then
    log "$tool: reusing verified $ARCHIVE"
    return
  fi
  mkdir -p "$DIR/downloads"
  log "$tool: downloading $url"
  curl -fsSL --retry 3 -o "$ARCHIVE.part" "$url" || die "$tool: download failed: $url"
  actual=$(sha256_of "$ARCHIVE.part")
  if [[ $actual != "$sha" ]]; then
    rm -f "$ARCHIVE.part"
    die "$tool: checksum mismatch for $url: expected $sha, got $actual; nothing extracted"
  fi
  mv "$ARCHIVE.part" "$ARCHIVE"
}

# unpack ARCHIVE INTO: archives are extracted, a bare executable is copied.
unpack() {
  local archive=$1 into=$2
  case "$archive" in
    *.tar.gz | *.tgz) tar -xzf "$archive" -C "$into" ;;
    *.zip) unzip -q "$archive" -d "$into" ;;
    *) cp "$archive" "$into/" ;;
  esac
}

install_binary() {
  local tool=$1 dest=$2 bin found
  bin=$(pin "$tool" BIN)
  found=$(find "$STAGING" -type f \( -name "$bin" -o -name "$(basename "$ARCHIVE")" \) | head -n 1)
  [[ -n $found ]] || die "$tool: $bin not found in $(basename "$ARCHIVE")"
  mkdir -p "$dest" "$DIR/tools/bin"
  install -m 0755 "$found" "$dest/$bin"
  ln -sfn "$dest/$bin" "$DIR/tools/bin/$bin"
}

install_plugin() {
  local tool=$1 dest=$2
  mkdir -p "$dest"
  cp -R "$STAGING/." "$dest/"
  [[ -f $dest/plugin.yaml ]] || die "$tool: no plugin.yaml in $(basename "$ARCHIVE")"
}

install_dir() {
  local tool=$1 version=$2 plugin
  if [[ $tool == helm-unittest ]]; then
    plugin=$(pin "$tool" PLUGIN)
    echo "$DIR/helm-plugins/$plugin"
  else
    echo "$DIR/tools/$tool-$version"
  fi
}

# installed TOOL DEST SHA: true when DEST holds TOOL from the pinned download, binary or plugin
# included; the tools/bin symlink of a binary is recreated so a deleted link cannot hide it.
installed() {
  local tool=$1 dest=$2 sha=$3 bin
  [[ -f $dest/$STAMP && "$(cat "$dest/$STAMP")" == "$sha" ]] || return 1
  if [[ $tool == helm-unittest ]]; then
    [[ -f $dest/plugin.yaml ]]
    return
  fi
  bin=$(pin "$tool" BIN)
  [[ -x $dest/$bin ]] || return 1
  mkdir -p "$DIR/tools/bin"
  ln -sfn "$dest/$bin" "$DIR/tools/bin/$bin"
}

fetch_tool() {
  local tool=$1 version url sha dest
  version=$(pin "$tool" VERSION)
  url=$(pin "$tool" "URL_$PLATFORM_KEY")
  sha=$(pin "$tool" "SHA256_$PLATFORM_KEY")
  [[ $sha =~ ^[0-9a-f]{64}$ ]] || die "$tool: malformed SHA-256 '$sha'"
  dest=$(install_dir "$tool" "$version")
  if installed "$tool" "$dest" "$sha"; then
    log "$tool $version: up to date in $dest"
    return
  fi
  download "$tool" "$url" "$sha"
  rm -rf "$dest"
  STAGING=$(mktemp -d "${TMPDIR:-/tmp}/ops-tools.XXXXXX")
  unpack "$ARCHIVE" "$STAGING"
  if [[ $tool == helm-unittest ]]; then install_plugin "$tool" "$dest"; else install_binary "$tool" "$dest"; fi
  rm -rf "$STAGING"
  STAGING=""
  echo "$sha" >"$dest/$STAMP"
  log "$tool $version: installed in $dest"
}

main() {
  local tool selected
  load_pins
  [[ -n ${OPS_TOOLS:-} ]] || die "OPS_TOOLS is not set in $PINS"
  PLATFORM=${OPS_TOOLS_PLATFORM:-$(detect_platform)}
  PLATFORM_KEY=$(upper_key "$PLATFORM")
  selected=${*:-$OPS_TOOLS}
  for tool in $selected; do
    [[ " $OPS_TOOLS " == *" $tool "* ]] || die "unknown tool '$tool' (known: $OPS_TOOLS)"
  done
  for tool in $selected; do
    fetch_tool "$tool"
  done
  log "done: binaries in $DIR/tools/bin, Helm plugins in $DIR/helm-plugins ($PLATFORM)"
}

main "$@"
