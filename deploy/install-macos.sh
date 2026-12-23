#!/usr/bin/env bash
set -euo pipefail

APPLY=0
NO_LAUNCHCTL=0
BINARY=""
VERSION="1.2.1"
CONFIG_DIR="${HOME}/.config/openrunner"
DATA_DIR="${HOME}/.local/share/openrunner"
BIN_LINK="${HOME}/.local/bin/openrunner"
AGENT_DIR="${HOME}/Library/LaunchAgents"
LOG_DIR="${HOME}/Library/Logs/openrunner"
LABEL="com.openrunner.agent"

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
Usage: install-macos.sh [OPTIONS]

Installs the openrunner binary, configuration directory, data directory,
and LaunchAgent plist for macOS. Runs in dry-run mode unless --apply is passed.

Options:
  --apply              Apply changes to the system (default: dry-run)
  --binary PATH        Path to the compiled openrunner binary (required)
  --version VERSION    Version directory name (default: 1.2.1)
  --config-dir DIR     Configuration directory (default: $HOME/.config/openrunner)
  --data-dir DIR       Data directory (default: $HOME/.local/share/openrunner)
  --bin-link PATH      Symlink path (default: $HOME/.local/bin/openrunner)
  --agent-dir DIR      LaunchAgents directory (default: $HOME/Library/LaunchAgents)
  --log-dir DIR        Log directory (default: $HOME/Library/Logs/openrunner)
  --label LABEL        LaunchAgent label (default: com.openrunner.agent)
  --no-launchctl       Skip launchctl bootout/bootstrap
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
        *$'\n'*|*$'\r'*|*\"*|*\\*) die "$name contains unsupported characters: $val" ;;
    esac
}

validate_ident() {
    local kind="$1"
    local val="$2"
    if [[ -z "$val" || "$val" == "." || "$val" == ".." ]]; then
        die "invalid $kind string: $val"
    fi
    if [[ ! "$val" =~ ^[A-Za-z0-9._-]+$ ]]; then
        die "$kind may only contain ASCII letters, digits, '.', '_' and '-': $val"
    fi
}

escape_xml() {
    local s="$1"
    s="${s//&/&amp;}"
    s="${s//</&lt;}"
    s="${s//>/&gt;}"
    s="${s//\"/&quot;}"
    s="${s//\'/&apos;}"
    printf '%s' "$s"
}

parse_args() {
    while [[ "$#" -gt 0 ]]; do
        case "$1" in
            --apply) APPLY=1; shift ;;
            --no-launchctl) NO_LAUNCHCTL=1; shift ;;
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
            --agent-dir)
                require_value "$@"
                AGENT_DIR="$2"
                shift 2
                ;;
            --log-dir)
                require_value "$@"
                LOG_DIR="$2"
                shift 2
                ;;
            --label)
                require_value "$@"
                LABEL="$2"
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

install_atomic_file() {
    local src="$1"
    local dst="$2"
    local mode="$3"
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
    mv -f "$tmp" "$dst"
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
    printf 'data_dir = "%s"\nbin_link = "%s"\n' "$DATA_DIR" "$BIN_LINK" >"$tmp"
    chmod 0600 "$tmp"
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

write_launchagent_plist() {
    local plist_path="$AGENT_DIR/$LABEL.plist"
    if [[ "$APPLY" -eq 0 ]]; then
        printf '[dry-run] write LaunchAgent plist %q (mode 0644)\n' "$plist_path"
        return 0
    fi
    local x_label x_bin x_data x_cfg x_out x_err
    x_label="$(escape_xml "$LABEL")"
    x_bin="$(escape_xml "$BIN_LINK")"
    x_data="$(escape_xml "$DATA_DIR")"
    x_cfg="$(escape_xml "$CONFIG_DIR/config.toml")"
    x_out="$(escape_xml "$LOG_DIR/openrunner.out.log")"
    x_err="$(escape_xml "$LOG_DIR/openrunner.err.log")"

    local tmp
    tmp="$(mktemp "${AGENT_DIR}/.${LABEL}.plist.XXXXXX")"
    TMP_PATHS+=("$tmp")
    cat >"$tmp" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>${x_label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>${x_bin}</string>
    <string>run</string>
  </array>
  <key>WorkingDirectory</key>
  <string>${x_data}</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>OPENRUNNER_CONFIG</key>
    <string>${x_cfg}</string>
    <key>PATH</key>
    <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>StandardOutPath</key>
  <string>${x_out}</string>
  <key>StandardErrorPath</key>
  <string>${x_err}</string>
</dict>
</plist>
EOF
    chmod 0644 "$tmp"
    mv -f "$tmp" "$plist_path"
    if command -v plutil >/dev/null 2>&1; then
        plutil -lint "$plist_path"
    fi
}

reload_launchagent() {
    local plist_path="$AGENT_DIR/$LABEL.plist"
    if [[ "$NO_LAUNCHCTL" -eq 1 ]]; then
        return 0
    fi
    local domain
    domain="gui/$(id -u)"
    if [[ "$APPLY" -eq 0 ]]; then
        printf '[dry-run] launchctl bootout %q || true\n' "${domain}/${LABEL}"
        printf '[dry-run] launchctl bootstrap %q %q\n' "$domain" "$plist_path"
        return 0
    fi
    launchctl bootout "${domain}/${LABEL}" 2>/dev/null || true
    # bootout returns while the old process still ends, and bootstrap fails
    # until it is gone.
    local waited=0
    while launchctl print "${domain}/${LABEL}" >/dev/null 2>&1; do
        [[ "$waited" -lt 60 ]] || die "the old agent did not end within 60 seconds: ${domain}/${LABEL}"
        sleep 1
        waited=$((waited + 1))
    done
    launchctl bootstrap "$domain" "$plist_path"
}

main() {
    parse_args "$@"
    [[ -n "$BINARY" ]] || die "--binary is required"
    [[ -f "$BINARY" && -x "$BINARY" ]] || die "binary does not exist or is not executable: $BINARY"
    validate_ident "version" "$VERSION"
    validate_ident "label" "$LABEL"
    validate_abs_path "config-dir" "$CONFIG_DIR"
    validate_abs_path "data-dir" "$DATA_DIR"
    validate_abs_path "bin-link" "$BIN_LINK"
    validate_abs_path "agent-dir" "$AGENT_DIR"
    validate_abs_path "log-dir" "$LOG_DIR"

    local version_dir="$DATA_DIR/versions/$VERSION"
    local installed_bin="$version_dir/openrunner"

    run_or_plan mkdir -p "$CONFIG_DIR" "$DATA_DIR" "$DATA_DIR/versions" "$version_dir" "$LOG_DIR" "$AGENT_DIR"
    run_or_plan chmod 0750 "$CONFIG_DIR" "$DATA_DIR" "$DATA_DIR/versions" "$version_dir" "$LOG_DIR"

    install_atomic_file "$BINARY" "$installed_bin" "0755"
    update_symlink_atomic "$installed_bin" "$BIN_LINK"
    install_default_config
    write_launchagent_plist
    reload_launchagent

    if [[ "$APPLY" -eq 1 ]]; then
        printf 'Installed openrunner %s -> %s (%s)\n' "$VERSION" "$BIN_LINK" "$AGENT_DIR/$LABEL.plist"
    else
        printf 'Dry-run complete. Re-run with --apply to install.\n'
    fi
}

main "$@"
