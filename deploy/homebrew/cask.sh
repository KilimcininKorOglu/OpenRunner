#!/usr/bin/env bash
# Installs and removes the service for the cask. The files that belong to the
# release are beside this script.
#
# Usage: cask.sh install VERSION
#        cask.sh remove
set -euo pipefail

label=com.openrunner.agent
config_dir="$HOME/.config/openrunner"
data_dir="$HOME/.local/share/openrunner"
link="$HOME/.local/bin/openrunner"
plist="$HOME/Library/LaunchAgents/$label.plist"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
service="gui/$(id -u)/$label"

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

is_release() {
    [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
}

# Whether release $1 is newer than release $2.
is_newer() {
    is_release "$1" && [[ "$1" != "$2" ]] &&
        [[ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -n 1)" == "$1" ]]
}

# The version that the link leads to, or nothing.
installed_version() {
    if [[ -L "$link" ]]; then
        basename "$(dirname "$(readlink "$link")")"
    fi
}

# An agent with another config file belongs to an installation in other
# directories, whose registrations the service would lose.
refuse_other_directories() {
    [[ -f "$plist" ]] || return 0
    local config
    config="$(plutil -extract EnvironmentVariables.OPENRUNNER_CONFIG raw -o - "$plist")" ||
        die "cannot read the config file of the service from $plist"
    [[ "$config" == "$config_dir/config.toml" ]] ||
        die "$plist uses $config. Update that installation with 'openrunner update'."
}

# The first installation starts the service. After that a running service sees
# the new link, lets its jobs end and restarts itself, and a stopped one stays
# stopped.
install_version() {
    local version="$1" installed
    is_release "$version" || die "not a release version: $version"
    refuse_other_directories
    installed="$(installed_version)"
    if is_newer "$installed" "$version"; then
        printf 'Keeping openrunner %s, which is newer than %s.\n' "$installed" "$version"
        return 0
    fi
    if [[ "$installed" == "$version" ]] && cmp -s "$link" "$here/openrunner"; then
        return 0
    fi
    # With this mark the system holds the service back until someone confirms it.
    xattr -dr com.apple.quarantine "$here"
    local options=(--apply --binary "$here/openrunner" --version "$version" --label "$label")
    if [[ -n "$installed" ]]; then
        options+=(--no-launchctl)
    fi
    "$here/install-macos.sh" "${options[@]}"
}

# Whether the calling brew command puts a version in the place of this one. It
# runs the removal of the old version then too.
is_replaced() {
    local caller word
    caller="$(ps -ww -o command= -p "$PPID")"
    [[ "$caller" == */brew.rb\ * ]] || return 1
    for word in ${caller#*/brew.rb }; do
        case "$word" in
            -*) ;;
            install | reinstall | upgrade) return 0 ;;
            *) return 1 ;;
        esac
    done
    return 1
}

is_loaded() {
    launchctl print "$service" >/dev/null 2>&1
}

stop_service() {
    is_loaded || return 0
    launchctl bootout "$service"
    local waited=0
    while is_loaded; do
        [[ "$waited" -lt 60 ]] || die "the service did not end within 60 seconds: $service"
        sleep 1
        waited=$((waited + 1))
    done
}

remove() {
    if is_replaced; then
        return 0
    fi
    stop_service
    rm -f -- "$plist"
    if [[ "$(readlink "$link" || true)" == "$data_dir/versions/"* ]]; then
        rm -f -- "$link"
    fi
    rm -rf -- "$data_dir/versions"
}

case "${1:-}" in
    install) install_version "${2:-}" ;;
    remove) remove ;;
    *) die "usage: cask.sh install VERSION | remove" ;;
esac
