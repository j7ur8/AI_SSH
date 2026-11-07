#!/bin/sh
# Reads or writes the release version in every place it is declared.
#
# Usage:
#   scripts/bump-version.sh --check          report the versions and fail if they disagree
#   scripts/bump-version.sh --print          print the agreed version
#   scripts/bump-version.sh --set 0.2.0      write the version and sync Cargo.lock
#
# The version lives in the Cargo workspace manifest alone now that the desktop
# app is gone; the check keeps the failure mode of the old three-file sync.

set -eu

PROJECT_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
CARGO_TOML="${PROJECT_ROOT}/Cargo.toml"

fail() {
  printf '%s\n' "$1" >&2
  exit 1
}

# Reads the workspace version from the [workspace.package] table, so a dependency
# version elsewhere in the file cannot be mistaken for it.
read_cargo_version() {
  awk '
    /^\[workspace\.package\]/ { in_table = 1; next }
    /^\[/ { in_table = 0 }
    in_table && /^version[[:space:]]*=/ {
      gsub(/.*=[[:space:]]*"/, "")
      gsub(/".*/, "")
      print
      exit
    }
  ' "${CARGO_TOML}"
}

check_versions() {
  cargo_version=$(read_cargo_version)

  [ -n "${cargo_version}" ] || fail "cannot read the version from ${CARGO_TOML}"

  printf '%s\n' "${cargo_version}"
}

validate_semver() {
  case "$1" in
    *[!0-9.]* | "" | .* | *.) fail "version \"$1\" is not a plain X.Y.Z version" ;;
  esac
  [ "$(printf '%s' "$1" | awk -F. '{print NF}')" -eq 3 ] ||
    fail "version \"$1\" must have exactly three dot-separated parts"
}

# True when $1 is strictly newer than $2, comparing each numeric part.
is_newer() {
  [ "$1" != "$2" ] && [ "$(printf '%s\n%s\n' "$1" "$2" | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)" = "$1" ]
}

set_version() {
  version="$1"

  # Cargo.toml: only the [workspace.package] version, never a dependency's.
  awk -v version="${version}" '
    /^\[workspace\.package\]/ { in_table = 1; print; next }
    /^\[/ { in_table = 0 }
    { if (in_table && /^version[[:space:]]*=/) { print "version = \"" version "\"" } else { print } }
  ' "${CARGO_TOML}" > "${CARGO_TOML}.tmp"
  mv "${CARGO_TOML}.tmp" "${CARGO_TOML}"

  # Workspace member versions are recorded in the lockfile; keep it in step so a
  # release build does not rewrite it.
  (cd "${PROJECT_ROOT}" && cargo metadata --format-version 1 >/dev/null 2>&1) ||
    fail "cannot refresh Cargo.lock after changing the version"
}

case "${1:-}" in
  --check)
    version=$(check_versions)
    printf 'versions agree on %s\n' "${version}"
    ;;
  --print)
    check_versions
    ;;
  --set)
    [ $# -eq 2 ] || fail "--set needs exactly one version argument"
    target="$2"
    validate_semver "${target}"
    current=$(check_versions)
    if [ "${target}" = "${current}" ]; then
      printf 'already at %s\n' "${target}"
      exit 0
    fi
    is_newer "${target}" "${current}" ||
      fail "${target} is not newer than the current version ${current}"
    set_version "${target}"
    check_versions >/dev/null
    printf 'updated %s -> %s\n' "${current}" "${target}"
    ;;
  *)
    sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
    exit 1
    ;;
esac
