#!/bin/bash
# Builds the static ICU4C libraries that crates/openrunner-icu links on
# Windows.
#
# Usage: tools/icu/build-msvc.sh RUST_TARGET
#
# Runs in the bash of MSYS2 with the environment of the Visual C++ compiler
# for the target (vcvarsall.bat), with python3 on PATH and with the make of
# MSYS2, since a make built for Windows does not know its paths. The machine
# has to run programs of the target, because the data step runs the ICU tools.
# The release, its digests, the filter and the output directory are those of
# build.sh.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
target=$1
case $target in
    x86_64-pc-windows-msvc) system=x86_64-pc-mingw64 ;;
    aarch64-pc-windows-msvc) system=aarch64-pc-mingw64 ;;
    *)
        echo "$target: not a Windows target of this script" >&2
        exit 1
        ;;
esac

# The value of a variable of build.sh.
pin() {
    sed -n "s/^$1=//p" "$here/build.sh"
}
release=$(pin release)
files=$(pin files)
url=https://github.com/unicode-org/icu/releases/download/release-$release

if [ -n "${OPENRUNNER_ICU_DIR:-}" ]; then
    root=$(cygpath -u "$OPENRUNNER_ICU_DIR")
else
    root=$(cygpath -u "$USERPROFILE")/.cache/openrunner-icu
fi
out=$root/$target
src=$root/src-$release/icu/source
build=$root/build-$target

current() {
    for file in build-msvc.sh build.sh filter.json; do
        cmp -s "$here/$file" "$out/$file" || return 1
    done
}
if [ -f "$out/lib/icudata.lib" ] && current; then
    exit 0
fi

# The linker of Visual C++ has the name of a program of MSYS2.
compiler=$(command -v cl)
PATH=$(dirname "$compiler"):$PATH
export PATH

fetch() {
    file=$root/download/$1
    if [ ! -f "$file" ]; then
        mkdir -p "$root/download"
        curl -fsSL --retry 3 -o "$file.part" "$url/$1"
        mv "$file.part" "$file"
    fi
    if [ "$(sha512sum "$file" | cut -d ' ' -f 1)" != "$2" ]; then
        echo "$1: the SHA-512 digest does not match; delete $file and run again" >&2
        exit 1
    fi
}

logged() {
    log=$1
    shift
    if ! "$@" > "$log" 2>&1; then
        # A parallel build goes on after its first error.
        awk '/[Ee]rror/ && shown++ < 40' "$log" >&2
        echo "the end of the log:" >&2
        tail -n 60 "$log" >&2
        echo "failed; the whole log is $log" >&2
        exit 1
    fi
}

fetch "icu4c-$files-src.tgz" "$(pin src_sha512)"
fetch "icu4c-$files-data.zip" "$(pin data_sha512)"
rm -rf "$root/src-$release" "$build" "$out"
mkdir -p "$root/src-$release" "$build" "$out/lib"
tar -xzf "$root/download/icu4c-$files-src.tgz" -C "$root/src-$release"
rm -rf "$src/data"
python3 -I -m zipfile -e "$(cygpath -m "$root/download/icu4c-$files-data.zip")" "$(cygpath -m "$src")"

ICU_DATA_FILTER_FILE=$(cygpath -m "$here/filter.json")
export ICU_DATA_FILTER_FILE
# The configure script adds this option, which looks like a path to MSYS2.
export MSYS2_ARG_CONV_EXCL="/fp:"
flags="-O2 -Gy -MT"
cd "$build"
logged configure.log env CC=cl CXX=cl CFLAGS="$flags" CXXFLAGS="$flags -std:c++17" \
    "$src/configure" --build="$system" --host="$system" \
    --enable-static --disable-shared --disable-tests --disable-samples --disable-extras \
    --disable-layoutex --disable-icuio --with-data-packaging=static
logged make.log /usr/bin/make -j"$(nproc)"
# With this compiler "make install" installs the empty stub of the data library.
ls -l lib
if [ "$(stat -c %s lib/sicudt.lib)" -lt 100000 ]; then
    echo "sicudt.lib holds no data" >&2
    exit 1
fi
cp lib/sicuin.lib "$out/lib/icui18n.lib"
cp lib/sicuuc.lib "$out/lib/icuuc.lib"
cp lib/sicudt.lib "$out/lib/icudata.lib"
cp "$here/build-msvc.sh" "$here/build.sh" "$here/filter.json" "$out/"
echo "ICU for $target: $out"
