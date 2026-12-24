#!/usr/bin/env bash
# Writes the cask of a published version into the Homebrew tap. A second run for
# the same version changes nothing.
#
# Usage: deploy/homebrew/publish.sh VERSION ARCHIVE TAP_URL
set -euo pipefail

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

[[ "$#" -eq 3 ]] || die "usage: publish.sh VERSION ARCHIVE TAP_URL"
version="$1"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "not a release version: $version"
[[ -f "$2" ]] || die "no such archive: $2"
sha256="$(sha256_of "$2")"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
git clone --quiet --depth 1 "$3" "$work/tap"
cd "$work/tap"

cask=Casks/openrunner.rb
if [[ -f "$cask" ]]; then
    published="$(sed -n 's/^  version "\(.*\)"$/\1/p' "$cask")"
    newest="$(printf '%s\n%s\n' "$published" "$version" | sort -V | tail -n 1)"
    [[ "$newest" == "$version" ]] || die "the tap already has the newer version $published"
fi
mkdir -p Casks
sed -e "s/@VERSION@/$version/" -e "s/@SHA256@/$sha256/" "$here/openrunner.rb" >"$cask"
git add -- "$cask"
if git diff --cached --quiet; then
    printf 'The tap already has openrunner %s.\n' "$version"
    exit 0
fi
git -c user.name='github-actions[bot]' \
    -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
    commit --quiet -m "openrunner $version"
git push --quiet origin HEAD
