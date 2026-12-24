#!/usr/bin/env bash
# Builds the archive that the Homebrew cask installs.
#
# Usage: deploy/homebrew/build.sh BINARY OUT_DIR
set -euo pipefail

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

[[ "$#" -eq 2 ]] || die "usage: build.sh BINARY OUT_DIR"
[[ -f "$1" ]] || die "no such binary: $1"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
stage="$(mktemp -d)"
trap 'rm -rf -- "$stage"' EXIT

cp "$1" "$stage/openrunner"
cp "$here"/{cask,openrunner}.sh "$here"/../install-macos.sh "$stage/"
chmod 0755 "$stage"/openrunner "$stage"/*.sh
cp "$here"/../../LICENSE-{MIT,APACHE} "$stage/"
mkdir -p "$2"
tar -czf "$2/openrunner-darwin-arm64.tar.gz" -C "$stage" \
    openrunner cask.sh openrunner.sh install-macos.sh LICENSE-MIT LICENSE-APACHE
