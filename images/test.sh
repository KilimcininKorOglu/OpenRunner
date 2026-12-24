#!/usr/bin/env bash
# Checks a job image the way a job uses it: as its default user, with
# HOME=/github/home on an empty directory of the host.
#
# Usage: images/test.sh go|rust|node|python|full IMAGE
set -euo pipefail

if [ $# -ne 2 ]; then
  echo "usage: $0 go|rust|node|python|full IMAGE" >&2
  exit 2
fi
target=$1
image=$2

# The commands that OpenRunner itself runs in a job container.
needed="sh bash tail find chown rm"
common="git curl tar zstd xz unzip zip jq make sudo ssh file gh upx rsync patch"
case "$target" in
  go) tools="go gofmt" ;;
  rust) tools="rustup rustc cargo cargo-clippy rustfmt gcc musl-gcc pkg-config" ;;
  node) tools="node npm npx yarn pnpm" ;;
  python) tools="python python3 pip pipx uv gcc" ;;
  full) tools="gcc g++ cmake ninja shellcheck sqlite3 psql mysql minisign node npm yarn python3 docker wget yq" ;;
  *) echo "unknown target: $target" >&2; exit 2 ;;
esac

# Runs in the container; the arguments are the target and the commands.
checks=$(cat <<'EOF'
set -eu
target=$1
shift
missing=
for tool in "$@"; do
  command -v "$tool" >/dev/null || missing="$missing $tool"
done
if [ -n "$missing" ]; then
  echo "missing commands:$missing" >&2
  exit 1
fi
test "$HOME" = /github/home
test "$(id -u)" = 0
test "$ImageOS" = ubuntu24
if [ -n "${AGENT_TOOLSDIRECTORY:-}" ]; then
  echo "AGENT_TOOLSDIRECTORY leads away from the tool cache of the server" >&2
  exit 1
fi
sudo -n true
git --version
gh --version | head -n 1
upx --version | head -n 1
ldconfig -p | grep -q 'libatomic\.so\.1'
# The certificates; the API of GitHub refuses shared addresses at times.
curl -fsS -o /dev/null https://github.com/robots.txt
cd "$(mktemp -d)"
case "$target" in
  go)
    go version
    printf 'package main\n\nfunc main() { println("built") }\n' > main.go
    go build -o hello main.go
    ./hello 2>&1 | grep -qx built
    ;;
  rust)
    cargo --version
    cargo new --quiet --vcs none hello
    cd hello
    cargo clippy --quiet -- -D warnings
    cargo fmt --check
    cargo run --quiet | grep -qx 'Hello, world!'
    ;;
  node)
    node --version
    test "$(node -p '6 * 7')" = 42
    yarn --version
    pnpm --version
    npm install --silent --no-audit --no-fund is-number
    ;;
  python)
    python --version
    uv --version
    pip install --quiet --root-user-action=ignore six
    python -c 'import six'
    python -m venv venv
    venv/bin/python -m pip --version
    ;;
  full)
    printf 'int main(void) { return 0; }\n' > main.c
    printf 'cmake_minimum_required(VERSION 3.20)\nproject(hello C)\nadd_executable(hello main.c)\n' > CMakeLists.txt
    cmake -G Ninja -B build . >/dev/null
    cmake --build build >/dev/null
    build/hello
    test "$(sqlite3 :memory: 'select 6 * 7')" = 42
    psql --version
    mysql --version
    yarn --version
    docker --version
    ;;
esac
EOF
)

read -r -a commands <<< "$needed $common $tools"
docker run --rm -e HOME=/github/home --tmpfs /github/home:exec --entrypoint sh "$image" \
  -c "$checks" checks "$target" "${commands[@]}"
echo "$target: ok"
