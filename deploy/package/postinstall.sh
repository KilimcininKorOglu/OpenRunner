#!/bin/sh
# Runs after the files of the package are on the disk. A .deb gets "configure"
# or "abort-*", an .rpm gets the number of installed versions.
set -eu

case "${1:-}" in
    abort-*) exit 0 ;;
esac

root=${DPKG_ROOT:-}
package=$root/usr/lib/openrunner
link=$root/usr/local/bin/openrunner
unit=$root/usr/lib/systemd/system/openrunner.service
local_unit=$root/etc/systemd/system/openrunner.service

is_release() {
    printf '%s\n' "$1" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+'
}

# Whether release $1 is newer than release $2.
is_newer() {
    is_release "$1" && [ "$1" != "$2" ] &&
        [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -n 1)" = "$1" ]
}

has_systemctl() {
    command -v systemctl >/dev/null 2>&1
}

systemd_runs() {
    [ -d "$root/run/systemd/system" ]
}

# A running service sees the new link, lets its jobs end and restarts itself.
install_version() {
    set -- --apply --no-systemd --version "$1" \
        --binary "$package/openrunner" \
        --config-dir "$root/etc/openrunner" \
        --data-dir "$root/var/lib/openrunner" \
        --bin-link "$link"
    if [ -n "$root" ]; then
        set -- "$@" --no-user
    fi
    "$package/install.sh" "$@"
}

# A unit in /etc hides the one of the package.
drop_local_unit() {
    if [ ! -f "$local_unit" ]; then
        return 0
    fi
    if [ "$(cat "$local_unit")" != "$(cat "$unit")" ]; then
        echo "Keeping $local_unit, which differs from the unit of the package and is used instead of it."
        return 0
    fi
    rm -f "$local_unit"
    if has_systemctl && systemctl is-enabled --quiet openrunner; then
        systemctl reenable openrunner
    fi
}

start_service() {
    if has_systemctl; then
        systemctl enable openrunner
    fi
    if systemd_runs; then
        systemctl start openrunner
    fi
    echo "Add a repository or an organization with: sudo -u openrunner openrunner configure"
}

version=$(cat "$package/version")
first=1
installed=
if [ -e "$link" ] || [ -L "$link" ]; then
    first=0
    installed=$(basename "$(dirname "$(readlink -f "$link")")")
fi

if is_newer "$installed" "$version"; then
    echo "Keeping openrunner $installed, which is newer than the package ($version)."
else
    install_version "$version"
fi
drop_local_unit
if systemd_runs; then
    systemctl daemon-reload
fi
if [ "$first" -eq 1 ]; then
    start_service
fi
