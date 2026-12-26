#!/usr/bin/env bash
set -euo pipefail

APPLY=0
NO_USER=0
NO_SYSTEMD=0
BINARY=""
VERSION="1.5.1"
CONFIG_DIR="/etc/openrunner"
DATA_DIR="/var/lib/openrunner"
BIN_LINK="/usr/local/bin/openrunner"
UNIT_DIR="/etc/systemd/system"
HOST_SUDO=0
SUDOERS_DIR="/etc/sudoers.d"

# Turns off the unit settings that block sudo and system writes for host jobs.
HOST_SUDO_DROPIN='[Service]
NoNewPrivileges=false
ProtectSystem=false
ProtectHome=false
ProtectKernelTunables=false
LockPersonality=false
RestrictRealtime=false
'
HOST_SUDO_RULE='openrunner ALL=(ALL) NOPASSWD: ALL
'

TMP_PATHS=()
cleanup_tmps() {
    local p
    for p in "${TMP_PATHS[@]:-}"; do
        if [[ -n "$p" && -e "$p" ]]; then
            rm -rf -- "$p"
        fi
    done
}
trap cleanup_tmps EXIT

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
Usage: install.sh [OPTIONS]

Installs the openrunner binary, configuration directory, data directory,
and systemd service unit. Runs in dry-run mode unless --apply is passed.

Options:
  --apply              Apply changes to the system (default: dry-run)
  --binary PATH        Path to the compiled openrunner binary (required)
  --version VERSION    Version directory name (default: 1.5.1)
  --config-dir DIR     Configuration directory (default: /etc/openrunner)
  --data-dir DIR       Data directory (default: /var/lib/openrunner)
  --bin-link PATH      Symlink path (default: /usr/local/bin/openrunner)
  --unit-dir DIR       systemd unit directory (default: /etc/systemd/system)
  --no-user            Skip creating the openrunner user or chowning files
  --no-systemd         Skip installing/reloading the systemd unit
  --host-sudo          Let host jobs run sudo: install the drop-in
                       openrunner.service.d/host-sudo.conf and the sudoers
                       rule 'openrunner ALL=(ALL) NOPASSWD: ALL'. A later run
                       without this option keeps both files.
  --sudoers-dir DIR    sudoers include directory (default: /etc/sudoers.d)
  -h, --help           Show this help message
EOF
}

require_value() {
    local flag="$1"
    if [[ "$#" -lt 2 || -z "${2:-}" ]]; then
        die "$flag requires a non-empty value"
    fi
}

validate_abs_path() {
    local name="$1"
    local val="$2"
    if [[ -z "$val" || "$val" != /* || "$val" == "/" ]]; then
        die "$name must be a non-root absolute path: $val"
    fi
    case "$val" in
        *$'\n'*|*$'\r'*) die "$name must not contain newlines" ;;
    esac
}

validate_version() {
    local val="$1"
    if [[ -z "$val" || "$val" == "." || "$val" == ".." ]]; then
        die "invalid version string: $val"
    fi
    if [[ ! "$val" =~ ^[A-Za-z0-9._-]+$ ]]; then
        die "version may only contain ASCII letters, digits, '.', '_' and '-': $val"
    fi
    if [[ "$val" == "openrunner" ]]; then
        die "version must not be the name of the link in the versions directory: $val"
    fi
}

parse_args() {
    while [[ "$#" -gt 0 ]]; do
        case "$1" in
            --apply) APPLY=1; shift ;;
            --no-user) NO_USER=1; shift ;;
            --no-systemd) NO_SYSTEMD=1; shift ;;
            --host-sudo) HOST_SUDO=1; shift ;;
            --sudoers-dir)
                require_value "$@"
                SUDOERS_DIR="$2"
                shift 2
                ;;
            --binary)
                require_value "$@"
                BINARY="$2"
                shift 2
                ;;
            --version)
                require_value "$@"
                VERSION="$2"
                shift 2
                ;;
            --config-dir)
                require_value "$@"
                CONFIG_DIR="$2"
                shift 2
                ;;
            --data-dir)
                require_value "$@"
                DATA_DIR="$2"
                shift 2
                ;;
            --bin-link)
                require_value "$@"
                BIN_LINK="$2"
                shift 2
                ;;
            --unit-dir)
                require_value "$@"
                UNIT_DIR="$2"
                shift 2
                ;;
            -h|--help)
                usage
                exit 0
                ;;
            *)
                die "unknown option: $1"
                ;;
        esac
    done
}

run_or_plan() {
    if [[ "$APPLY" -eq 0 ]]; then
        printf '[dry-run]'
        printf ' %q' "$@"
        printf '\n'
        return 0
    fi
    "$@"
}

ensure_user() {
    if [[ "$NO_USER" -eq 1 ]]; then
        return 0
    fi
    if ! id -u openrunner >/dev/null 2>&1; then
        run_or_plan useradd --system --home-dir "$DATA_DIR" --shell /usr/sbin/nologin --user-group openrunner
    fi
    if getent group docker >/dev/null 2>&1; then
        run_or_plan usermod -aG docker openrunner
    fi
}

install_atomic_file() {
    local src="$1"
    local dst="$2"
    local mode="$3"
    local owner_needed="$4"
    local dst_dir
    dst_dir="$(dirname "$dst")"
    if [[ "$APPLY" -eq 0 ]]; then
        printf '[dry-run] install -m %s %q -> %q\n' "$mode" "$src" "$dst"
        return 0
    fi
    local tmp
    tmp="$(mktemp "${dst_dir}/.tmp.XXXXXX")"
    TMP_PATHS+=("$tmp")
    cp "$src" "$tmp"
    chmod "$mode" "$tmp"
    if [[ "$owner_needed" -eq 1 && "$NO_USER" -eq 0 ]]; then
        chown openrunner:openrunner "$tmp"
    fi
    mv -f "$tmp" "$dst"
}

# Refuses --host-sudo before any write when sudo cannot read the rule.
check_host_sudo() {
    if [[ "$HOST_SUDO" -eq 0 || "$APPLY" -eq 0 ]]; then
        return 0
    fi
    command -v visudo >/dev/null 2>&1 || die "--host-sudo requires visudo; install sudo first"
    [[ -d "$SUDOERS_DIR" ]] || die "sudoers include directory does not exist: $SUDOERS_DIR"
    printf '%s' "$HOST_SUDO_RULE" | visudo -cf - >/dev/null || die "visudo rejected the sudoers rule"
}

# Writes TEXT to DST with MODE through a temporary file in the same directory.
write_text_atomic() {
    local text="$1"
    local dst="$2"
    local mode="$3"
    if [[ "$APPLY" -eq 0 ]]; then
        printf '[dry-run] write %q (mode %s)\n' "$dst" "$mode"
        return 0
    fi
    local tmp
    tmp="$(mktemp "$(dirname "$dst")/.tmp.XXXXXX")"
    TMP_PATHS+=("$tmp")
    printf '%s' "$text" >"$tmp"
    chmod "$mode" "$tmp"
    mv -f "$tmp" "$dst"
}

install_sudoers_rule() {
    if [[ "$HOST_SUDO" -eq 1 ]]; then
        write_text_atomic "$HOST_SUDO_RULE" "$SUDOERS_DIR/openrunner" 0440
    fi
}

install_unit() {
    local unit_src="$1"
    if [[ "$NO_SYSTEMD" -eq 1 ]]; then
        return 0
    fi
    local unit="$UNIT_DIR/openrunner.service"
    local unit_changed=0
    if [[ -f "$unit" && "$(<"$unit")" != "$(<"$unit_src")" ]]; then
        unit_changed=1
    fi
    run_or_plan install -d -m 0755 "$UNIT_DIR"
    install_atomic_file "$unit_src" "$unit" "0644" "0"
    if [[ "$HOST_SUDO" -eq 1 ]]; then
        run_or_plan install -d -m 0755 "$UNIT_DIR/openrunner.service.d"
        write_text_atomic "$HOST_SUDO_DROPIN" "$UNIT_DIR/openrunner.service.d/host-sudo.conf" 0644
    fi
    run_or_plan systemctl daemon-reload
    if [[ "$unit_changed" -eq 1 ]]; then
        printf 'The service unit changes. A running service uses it after: systemctl restart openrunner\n'
    fi
}

install_default_config() {
    local cfg="$CONFIG_DIR/config.toml"
    if [[ -e "$cfg" ]]; then
        printf 'config already exists, keeping: %s\n' "$cfg"
        return 0
    fi
    if [[ "$APPLY" -eq 0 ]]; then
        printf '[dry-run] write default %q (mode 0600)\n' "$cfg"
        return 0
    fi
    local tmp
    tmp="$(mktemp "${CONFIG_DIR}/.config.toml.XXXXXX")"
    TMP_PATHS+=("$tmp")
    printf 'data_dir = "%s"\n' "$DATA_DIR" >"$tmp"
    chmod 0600 "$tmp"
    if [[ "$NO_USER" -eq 0 ]]; then
        chown openrunner:openrunner "$tmp"
    fi
    mv -f "$tmp" "$cfg"
}

update_symlink_atomic() {
    local target="$1"
    local link_path="$2"
    local link_dir
    link_dir="$(dirname "$link_path")"
    if [[ -d "$link_path" && ! -L "$link_path" ]]; then
        die "bin link path is a directory: $link_path"
    fi
    if [[ "$APPLY" -eq 0 ]]; then
        printf '[dry-run] symlink %q -> %q\n' "$link_path" "$target"
        return 0
    fi
    run_or_plan mkdir -p "$link_dir"
    local stage_dir
    stage_dir="$(mktemp -d "${link_dir}/.link.XXXXXX")"
    TMP_PATHS+=("$stage_dir")
    ln -s "$target" "$stage_dir/openrunner"
    mv -f "$stage_dir/openrunner" "$link_path"
}

escape_selinux_regex() {
    printf '%s' "$1" | sed 's/\\/\\\\/g; s/[.^$*+?(){}|]/\\&/g; s/\[/\\[/g; s/\]/\\]/g'
}

apply_selinux_fcontext() {
    local versions_dir="$1"
    local pattern
    pattern="$(escape_selinux_regex "$versions_dir")(/.*)?"
    if [[ "$APPLY" -eq 0 ]]; then
        run_or_plan semanage fcontext -a -t bin_t "$pattern"
    elif ! semanage fcontext -a -t bin_t "$pattern" 2>/dev/null; then
        semanage fcontext -m -t bin_t "$pattern"
    fi
    run_or_plan restorecon -RF "$versions_dir"
}

label_selinux_versions() {
    local versions_dir="$1"
    if ! command -v selinuxenabled >/dev/null 2>&1 || ! selinuxenabled; then
        return 0
    fi
    if [[ "$(id -u)" -eq 0 ]] && command -v semanage >/dev/null 2>&1 && command -v restorecon >/dev/null 2>&1; then
        apply_selinux_fcontext "$versions_dir"
        return 0
    fi
    if command -v chcon >/dev/null 2>&1; then
        run_or_plan chcon -R -t bin_t "$versions_dir"
    fi
}

main() {
    parse_args "$@"
    [[ -n "$BINARY" ]] || die "--binary is required"
    [[ -f "$BINARY" && -x "$BINARY" ]] || die "binary does not exist or is not executable: $BINARY"
    validate_version "$VERSION"
    validate_abs_path "config-dir" "$CONFIG_DIR"
    validate_abs_path "data-dir" "$DATA_DIR"
    validate_abs_path "bin-link" "$BIN_LINK"
    validate_abs_path "unit-dir" "$UNIT_DIR"
    validate_abs_path "sudoers-dir" "$SUDOERS_DIR"
    check_host_sudo

    local script_dir
    script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    local unit_src="$script_dir/openrunner.service"
    [[ -f "$unit_src" ]] || die "systemd unit file not found: $unit_src"

    if [[ "$APPLY" -eq 1 && "$NO_USER" -eq 0 ]]; then
        local uid
        uid="$(id -u)"
        if [[ "$uid" -ne 0 ]]; then
            die "--apply with user creation requires root (or pass --no-user)"
        fi
    fi

    local version_dir="$DATA_DIR/versions/$VERSION"
    local installed_bin="$version_dir/openrunner"

    ensure_user
    run_or_plan install -d -m 0750 "$CONFIG_DIR"
    run_or_plan install -d -m 0750 "$DATA_DIR"
    run_or_plan install -d -m 0750 "$DATA_DIR/versions"
    run_or_plan install -d -m 0750 "$version_dir"
    if [[ "$NO_USER" -eq 0 ]]; then
        run_or_plan chown openrunner:openrunner "$CONFIG_DIR" "$DATA_DIR" "$DATA_DIR/versions" "$version_dir"
    fi

    install_atomic_file "$BINARY" "$installed_bin" "0755" "1"
    label_selinux_versions "$DATA_DIR/versions"
    # The service can replace the link in its versions directory, so it can
    # install a new version itself.
    local service_link="$DATA_DIR/versions/openrunner"
    update_symlink_atomic "$installed_bin" "$service_link"
    update_symlink_atomic "$service_link" "$BIN_LINK"
    install_default_config

    install_sudoers_rule
    install_unit "$unit_src"

    if [[ "$APPLY" -eq 1 ]]; then
        printf 'Installed openrunner %s -> %s\n' "$VERSION" "$BIN_LINK"
    else
        printf 'Dry-run complete. Re-run with --apply to install.\n'
    fi
}

main "$@"
