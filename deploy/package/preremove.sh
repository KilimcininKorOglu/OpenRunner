#!/bin/sh
# Runs before the files of the package go. Only a removal stops the service: a
# .deb gets "remove" for it and an .rpm gets 0. An upgrade passes other words.
set -eu

case "${1:-}" in
    0 | remove) ;;
    *) exit 0 ;;
esac

if ! command -v systemctl >/dev/null 2>&1; then
    exit 0
fi
if [ -d "${DPKG_ROOT:-}/run/systemd/system" ]; then
    systemctl stop openrunner
fi
systemctl disable openrunner
