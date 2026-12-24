#!/usr/bin/env bash
# Builds the .deb and the .rpm package of one Linux binary.
#
# Usage: deploy/package/build.sh VERSION x64|arm64 BINARY OUT_DIR
set -euo pipefail

NFPM_VERSION=2.49.2

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

# The SHA-256 of the nfpm archive for this machine.
nfpm_sha256() {
    case "$1" in
        Linux_x86_64) echo 494554fc9105c0bcea5c5e8e6cb9b4ac155ff5b22f27501c9e9e8d8803ca1c15 ;;
        Linux_arm64) echo c8fbda66464c76d0dff238ac6edbca5d818c14b333a10611f7dd9a492b7cefde ;;
        Darwin_arm64) echo fefbb37d38ab236eb467d01ae231354e87bdeca49556fab0a3799d75de1900c5 ;;
        *) die "no nfpm for this machine: $1" ;;
    esac
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

# Puts the pinned nfpm into $1.
fetch_nfpm() {
    local machine
    machine="$(uname -m)"
    if [[ "$machine" == aarch64 ]]; then
        machine=arm64
    fi
    local platform expected
    platform="$(uname -s)_$machine"
    expected="$(nfpm_sha256 "$platform")"
    curl -fsSL -o "$1/nfpm.tar.gz" \
        "https://github.com/goreleaser/nfpm/releases/download/v${NFPM_VERSION}/nfpm_${NFPM_VERSION}_${platform}.tar.gz"
    [[ "$(sha256_of "$1/nfpm.tar.gz")" == "$expected" ]] || die "the nfpm archive has another SHA-256"
    tar -xzf "$1/nfpm.tar.gz" -C "$1" nfpm
}

[[ "$#" -eq 4 ]] || die "usage: build.sh VERSION x64|arm64 BINARY OUT_DIR"
version="$1"
binary="$3"
out="$4"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "not a release version: $version"
[[ -f "$binary" ]] || die "no such binary: $binary"
case "$2" in
    x64) goarch=amd64 deb_arch=amd64 rpm_arch=x86_64 ;;
    arm64) goarch=arm64 deb_arch=arm64 rpm_arch=aarch64 ;;
    *) die "unknown architecture: $2" ;;
esac

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
tools="$(mktemp -d)"
stage="$(mktemp -d)"
trap 'rm -rf -- "$tools" "$stage"' EXIT
fetch_nfpm "$tools"

cp "$here"/nfpm.yaml "$here"/{postinstall,preremove,postremove}.sh "$stage/"
cp "$here"/../install.sh "$here"/../openrunner.service "$here"/../../LICENSE-{MIT,APACHE} "$stage/"
cp "$binary" "$stage/openrunner"
printf '%s\n' "$version" >"$stage/version"

SOURCE_DATE_EPOCH="$(git -C "$here" log -1 --format=%ct)"
export SOURCE_DATE_EPOCH PACKAGE_VERSION="$version" PACKAGE_ARCH="$goarch"
cd "$stage"
"$tools/nfpm" package --config nfpm.yaml --packager deb --target "$out/openrunner_${version}_${deb_arch}.deb"
"$tools/nfpm" package --config nfpm.yaml --packager rpm --target "$out/openrunner-${version}-1.${rpm_arch}.rpm"
