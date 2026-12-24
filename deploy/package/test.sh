#!/usr/bin/env bash
# Installs, reinstalls and removes the packages of this machine's architecture
# in new containers, which have no running systemd.
#
# Usage: deploy/package/test.sh VERSION PACKAGE_DIR
set -euo pipefail

[[ "$#" -eq 2 ]] || { echo "usage: test.sh VERSION PACKAGE_DIR" >&2; exit 1; }
version="$1"
packages="$(cd "$2" && pwd)"
case "$(docker version --format '{{.Server.Arch}}')" in
    amd64) deb="openrunner_${version}_amd64.deb" rpm="openrunner-${version}-1.x86_64.rpm" ;;
    arm64) deb="openrunner_${version}_arm64.deb" rpm="openrunner-${version}-1.aarch64.rpm" ;;
    *) echo "no package for this machine" >&2; exit 1 ;;
esac

# The checks both package formats share. The shell in the container expands them.
# shellcheck disable=SC2016
checks='
set -eux
installed() {
    [ "$(openrunner --version)" = "$VERSION" ]
    [ "$(readlink /usr/local/bin/openrunner)" = /var/lib/openrunner/versions/openrunner ]
    [ "$(stat -c "%U %a" /etc/openrunner/config.toml)" = "openrunner 600" ]
}
removed() {
    [ ! -L /usr/local/bin/openrunner ]
    [ ! -e /usr/bin/openrunner ]
    [ ! -e /var/lib/openrunner/versions ]
    [ -f /etc/openrunner/config.toml ]
    [ -f /var/lib/openrunner/kept ]
}
'

run() {
    local image="$1" script="$2"
    docker run --rm --env VERSION="$version" --volume "$packages:/packages:ro" "$image" sh -c "$checks$script"
}

run ubuntu:24.04 "
apt-get update -qq
apt-get install -y -qq /packages/$deb
installed
touch /var/lib/openrunner/kept
apt-get install -y -qq --reinstall /packages/$deb
installed
apt-get remove -y -qq openrunner
removed
apt-get install -y -qq /packages/$deb
installed
apt-get purge -y -qq openrunner
[ ! -e /etc/openrunner ]
[ ! -e /var/lib/openrunner ]
"

run almalinux:9 "
dnf install -y -q /packages/$rpm
installed
rpm -V openrunner
touch /var/lib/openrunner/kept
dnf reinstall -y -q /packages/$rpm
installed
dnf remove -y -q openrunner
removed
"
echo "packages ok"
