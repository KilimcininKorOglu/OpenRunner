#!/usr/bin/env bash
# Builds one job image as openrunner-job:<name>.
#
#   images/build.sh <name> [<package>]
#
# The image with the tools changes only with its part of the Dockerfile, so its
# tag carries a hash of that part. When <package> has that tag, the build takes
# it from there and only the package updates on top are new. The classic builder
# proves that the files need no BuildKit.
set -euo pipefail

name=$1
package=${2:-openrunner-job}
dir=$(cd "$(dirname "$0")" && pwd)
export DOCKER_BUILDKIT=0

part=$(awk -v name="$name" '
  /^FROM/ { on = $NF == name || ($NF == "common" && name != "full") }
  on' "$dir/Dockerfile")
hash=$(printf '%s' "$part" | sha256sum | cut -c1-12)
arch=$(docker version --format '{{.Server.Arch}}')
tools="$package:tools-$name-$hash-$arch"

# Only a tag that does not exist is built. After another failure a new build
# would replace the layers that the servers have.
if [ $# -gt 1 ] && ! pulled=$(docker pull --quiet "$tools" 2>&1) \
  && ! grep -qE 'manifest unknown|: not found$' <<< "$pulled"; then
  echo "$pulled" >&2
  exit 1
fi
if docker image inspect "$tools" >/dev/null 2>&1; then
  echo "$name: the tools come from $tools"
else
  docker build --target "$name" -t "$tools" "$dir"
fi
docker build --no-cache --build-arg TOOLS="$tools" -t "openrunner-job:$name" "$dir/update"
