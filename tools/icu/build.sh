#!/bin/sh
# Builds the static ICU4C archives that crates/openrunner-icu links.
#
# Usage: tools/icu/build.sh RUST_TARGET...
#
# Each target lands in $OPENRUNNER_ICU_DIR/<target> (default
# ~/.cache/openrunner-icu/<target>): lib/libicui18n.a, lib/libicuuc.a,
# lib/libicudata.a, and copies of this script and filter.json. The build
# script of openrunner-icu compares those copies with the repository's, so a
# change to either file asks for a new build. A target whose copies match is
# not built again.
#
# The host target builds with the system C and C++ compilers and also gives
# the ICU tools a cross build needs. The musl targets build with zig: `zig`
# on PATH, or the command in ZIG (for example "python3 -m ziglang"). It must
# be the zig release zig_pin names; the script stops for any other.
set -eu

# The zig release of every musl build (the ICU archives here and the binary
# through cargo-zigbuild). Newer zig gives musl targets its own malloc over
# std.heap.SmpAllocator, which keeps freed memory on other CPUs' free lists:
# the process's anonymous memory grew with every job. See
# https://codeberg.org/ziglang/zig/issues/36969. Older zig uses musl's own
# malloc, which stays flat.
zig_pin=0.15.2
release=72-1
files=72_1
src_sha512=848c341b37c0ff077e34a95d92c6200d5aaddd0ee5e06134101a74e04deb08256a5e817c8aefab020986abe810b7827dd7b2169a60dacd250c298870518dcae8
data_sha512=9c7a85d22bcd27ccb8503ce3a64a0f88c6c495d6c0619398ec3a693f156dadd22bbc5c2993730cf6f25b4869206562f875c35ba35c462c6d3420d5d4e8de4faf
url=https://github.com/unicode-org/icu/releases/download/release-$release

here=$(cd "$(dirname "$0")" && pwd)
root=${OPENRUNNER_ICU_DIR:-$HOME/.cache/openrunner-icu}
src=$root/src-$release/icu/source
host=$(rustc -vV | sed -n 's/^host: //p')
jobs=$(getconf _NPROCESSORS_ONLN)
# PIC objects link into position-independent executables; sections let the
# linker drop the ICU code the crate never calls.
flags="-O2 -fPIC -ffunction-sections -fdata-sections"
options="--enable-static --disable-shared --disable-tests --disable-samples --disable-extras --disable-layoutex --disable-icuio --with-data-packaging=static"
export ICU_DATA_FILTER_FILE="$here/filter.json"

sha512() {
    if command -v sha512sum > /dev/null; then
        sha512sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 512 "$1" | cut -d ' ' -f 1
    fi
}

# Downloads a release file once and checks its digest on every run.
fetch() {
    file=$root/download/$1
    if [ ! -f "$file" ]; then
        mkdir -p "$root/download"
        curl -fsSL --retry 3 -o "$file.part" "$url/$1"
        mv "$file.part" "$file"
    fi
    if [ "$(sha512 "$file")" != "$2" ]; then
        echo "$1: the SHA-512 digest does not match; delete $file and run again" >&2
        exit 1
    fi
}

unpack() {
    if [ -d "$src" ]; then
        return
    fi
    tmp=$root/src-$release.part
    rm -rf "$tmp"
    mkdir -p "$tmp"
    tar -xzf "$root/download/icu4c-${files}-src.tgz" -C "$tmp"
    rm -rf "$tmp/icu/source/data"
    python3 -m zipfile -e "$root/download/icu4c-${files}-data.zip" "$tmp/icu/source"
    mv "$tmp" "$root/src-$release"
}

current() {
    cmp -s "$here/build.sh" "$1/build.sh" && cmp -s "$here/filter.json" "$1/filter.json"
}

mark() {
    cp "$here/build.sh" "$here/filter.json" "$1/"
}

# Runs a command with its output in a log; prints the log's end on failure.
logged() {
    log=$1
    shift
    if ! "$@" > "$log" 2>&1; then
        tail -n 40 "$log" >&2
        echo "failed; the whole log is $log" >&2
        exit 1
    fi
}

build_host() {
    build=$root/build-$host
    if [ -d "$build" ] && current "$build" && [ -f "$root/$host/lib/libicudata.a" ] && current "$root/$host"; then
        return
    fi
    rm -rf "$build" "$root/$host"
    mkdir -p "$build"
    cd "$build"
    if [ "$(uname -s)" = Darwin ]; then
        # The oldest macOS the Rust target supports.
        export MACOSX_DEPLOYMENT_TARGET=11.0
    fi
    # shellcheck disable=SC2086
    logged configure.log env CFLAGS="$flags" CXXFLAGS="$flags" \
        "$src/configure" $options --prefix="$root/$host"
    logged make.log make -j"$jobs"
    logged install.log make install
    mark "$build"
    mark "$root/$host"
}

zig_triple() {
    case $1 in
        x86_64-unknown-linux-musl) echo x86_64-linux-musl ;;
        aarch64-unknown-linux-musl) echo aarch64-linux-musl ;;
        *)
            echo "$1: no cross build is defined; build it on that host" >&2
            exit 1
            ;;
    esac
}

# Stops when the zig of a cross build is not the pinned release.
check_zig() {
    got=$($zig version)
    if [ "$got" != "$zig_pin" ]; then
        echo "$zig: zig $got; the musl builds need zig $zig_pin (zig_pin in $here/build.sh)" >&2
        exit 1
    fi
}

build_cross() {
    triple=$(zig_triple "$1")
    build=$root/build-$1
    rm -rf "$build" "$root/$1"
    mkdir -p "$build"
    cd "$build"
    # shellcheck disable=SC2086
    logged configure.log env CFLAGS="$flags" CXXFLAGS="$flags" \
        CC="$zig cc -target $triple" CXX="$zig c++ -target $triple" AR="$zig ar" RANLIB="$zig ranlib" \
        "$src/configure" --host="$triple" --with-cross-build="$root/build-$host" \
        $options --disable-tools --prefix="$root/$1"
    logged make.log make -j"$jobs"
    logged install.log make install
    mark "$root/$1"
    cd "$root"
    rm -rf "$build"
}

if [ $# -eq 0 ]; then
    echo "usage: $0 RUST_TARGET..." >&2
    exit 2
fi
zig=${ZIG:-zig}
for target in "$@"; do
    # Before the shortcut below: current archives do not make a wrong zig
    # right for the binary that links them.
    if [ "$target" != "$host" ]; then
        check_zig
    fi
    if [ -f "$root/$target/lib/libicudata.a" ] && current "$root/$target"; then
        continue
    fi
    fetch "icu4c-${files}-src.tgz" "$src_sha512"
    fetch "icu4c-${files}-data.zip" "$data_sha512"
    unpack
    build_host
    if [ "$target" != "$host" ]; then
        build_cross "$target"
    fi
    echo "ICU for $target: $root/$target"
done
