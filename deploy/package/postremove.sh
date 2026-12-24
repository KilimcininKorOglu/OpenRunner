#!/bin/sh
# Runs after the files of the package are gone. A .deb gets "remove" and later
# "purge", an .rpm gets 0 for a removal. An upgrade passes other words.
set -eu

root=${DPKG_ROOT:-}
data=$root/var/lib/openrunner
link=$root/usr/local/bin/openrunner
sudoers=$root/etc/sudoers.d/openrunner

# Removes the program. The registrations and the settings stay.
remove_program() {
    case "$(readlink "$link" || true)" in
        "$data"/versions/*) rm -f "$link" ;;
    esac
    rm -rf "$data/versions"
    if [ -d "$root/run/systemd/system" ]; then
        systemctl daemon-reload
    fi
}

# Removes the drop-in that install.sh --host-sudo wrote below $1.
remove_dropin() {
    rm -f "$1/openrunner.service.d/host-sudo.conf"
    if [ -d "$1/openrunner.service.d" ] && [ -z "$(ls -A "$1/openrunner.service.d")" ]; then
        rmdir "$1/openrunner.service.d"
    fi
}

purge() {
    rm -rf "$data" "$root/etc/openrunner"
    if [ -f "$sudoers" ] && [ "$(cat "$sudoers")" = 'openrunner ALL=(ALL) NOPASSWD: ALL' ]; then
        rm -f "$sudoers"
    fi
    remove_dropin "$root/etc/systemd/system"
    remove_dropin "$root/usr/lib/systemd/system"
}

case "${1:-}" in
    0 | remove) remove_program ;;
    purge) purge ;;
esac
