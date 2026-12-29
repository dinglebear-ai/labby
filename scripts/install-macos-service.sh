#!/usr/bin/env bash
set -euo pipefail

service_label="${LABBY_LAUNCHD_LABEL:-ai.dinglebear.labby}"
service_domain="gui/$(id -u)"
service_dir="${HOME}/Library/LaunchAgents"
plist_path="${service_dir}/${service_label}.plist"
binary_path="${LABBY_SERVICE_BIN:-${HOME}/.local/bin/labby}"
service_host="${LABBY_SERVICE_HOST:-127.0.0.1}"
service_port="${LABBY_SERVICE_PORT:-8765}"
service_auto_update="${LABBY_SERVICE_AUTO_UPDATE:-0}"
service_stage_updates="${LABBY_SERVICE_STAGE_UPDATES:-0}"
labby_home="${LABBY_HOME:-${HOME}/.labby}"
state_dir="${LABBY_STATE_DIR:-${labby_home}}"

usage() {
    cat <<'EOF'
Usage: scripts/install-macos-service.sh <install|restart|status|uninstall>

Install or manage the per-user macOS Labby LaunchAgent.

Environment overrides:
  LABBY_LAUNCHD_LABEL  LaunchAgent label (default: ai.dinglebear.labby)
  LABBY_SERVICE_BIN    Labby executable (default: ~/.local/bin/labby)
  LABBY_SERVICE_HOST   Bind host for install (default: 127.0.0.1)
  LABBY_SERVICE_PORT   Bind port for install (default: 8765)
  LABBY_SERVICE_AUTO_UPDATE  Enable daily updates inside the server: 0 or 1 (default: 0)
  LABBY_SERVICE_STAGE_UPDATES  Stage only; requires auto updates: 0 or 1 (default: 0)
  LABBY_HOME           Stable config/state/working directory (default: ~/.labby)
  LABBY_STATE_DIR      Log directory (default: ~/.labby)
EOF
}

require_macos() {
    if [[ "$(uname -s)" != "Darwin" ]]; then
        echo "error: the macOS Labby service requires Darwin" >&2
        exit 1
    fi
}

validate_service_paths() {
    if [[ "$binary_path" != /* ]]; then
        echo "error: LABBY_SERVICE_BIN must be an absolute path: $binary_path" >&2
        exit 1
    fi
    if [[ "$state_dir" != /* ]]; then
        echo "error: LABBY_STATE_DIR must be an absolute path: $state_dir" >&2
        exit 1
    fi
    if [[ "$labby_home" != /* ]]; then
        echo "error: LABBY_HOME must be an absolute path: $labby_home" >&2
        exit 1
    fi
}

xml_escape() {
    # Bash changed the meaning of `&` in parameter-substitution replacements;
    # sed keeps this identical on macOS Bash 3.2 and current Linux Bash.
    printf '%s' "$1" | sed \
        -e 's/&/\&amp;/g' \
        -e 's/</\&lt;/g' \
        -e 's/>/\&gt;/g' \
        -e 's/"/\&quot;/g' \
        -e "s/'/\\&apos;/g"
}

write_plist() {
    local temp_path
    local escaped_binary
    local escaped_working_dir
    local escaped_log_dir
    local escaped_label
    local escaped_host
    local escaped_port
    local update_argument=""
    local escaped_path
    local escaped_home
    escaped_path=$(xml_escape "$PATH")
    escaped_home=$(xml_escape "$HOME")
    if [[ "$service_auto_update" == 1 ]]; then
        update_argument='<string>--auto-update</string>'
        if [[ "$service_stage_updates" == 1 ]]; then
            update_argument+='<string>--stage-updates</string>'
        fi
    fi

    escaped_binary=$(xml_escape "$binary_path")
    escaped_working_dir=$(xml_escape "$labby_home")
    escaped_log_dir=$(xml_escape "$state_dir")
    escaped_label=$(xml_escape "$service_label")
    escaped_host=$(xml_escape "$service_host")
    escaped_port=$(xml_escape "$service_port")
    mkdir -p "$service_dir" "$labby_home" "$state_dir"
    temp_path=$(mktemp "${plist_path}.tmp.XXXXXX")
    trap 'rm -f "$temp_path"' RETURN

    cat >"$temp_path" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>${escaped_label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>${escaped_binary}</string>
        <string>serve</string>
        ${update_argument}
        <string>--host</string>
        <string>${escaped_host}</string>
        <string>--port</string>
        <string>${escaped_port}</string>
        <string>--log-level</string>
        <string>info</string>
    </array>
    <key>WorkingDirectory</key>
    <string>${escaped_working_dir}</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>${escaped_path}</string>
        <key>LABBY_HOME</key>
        <string>${escaped_working_dir}</string>
        <key>HOME</key>
        <string>${escaped_home}</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>5</integer>
    <key>StandardOutPath</key>
    <string>${escaped_log_dir}/serve.log</string>
    <key>StandardErrorPath</key>
    <string>${escaped_log_dir}/serve.error.log</string>
</dict>
</plist>
EOF

    plutil -lint "$temp_path" >/dev/null
    install -m 644 "$temp_path" "$plist_path"
    rm -f "$temp_path"
    trap - RETURN
}

# Value that the installed LaunchAgent passes to `labby serve` for option $1.
# Empty when the arguments do not name the option.
installed_argument() {
    plutil -extract ProgramArguments xml1 -o - "$plist_path" 2>/dev/null |
        awk -v option="$1" '
            !/<string>.*<\/string>/ { next }
            { sub(/^[^<]*<string>/, ""); sub(/<\/string>[^>]*$/, "") }
            follows { value = $0; follows = 0; next }
            $0 == option { follows = 1 }
            index($0, option "=") == 1 { value = substr($0, length(option) + 2) }
            END { print value }
        ' | sed -e 's/&lt;/</g' -e 's/&gt;/>/g' -e 's/&amp;/\&/g'
}

stop_loaded_service() {
    if launchctl print "${service_domain}/${service_label}" >/dev/null 2>&1; then
        launchctl bootout "${service_domain}/${service_label}"
        return
    else
        local status=$?
        # launchctl uses EX_NOTFOUND (113) when the service is not loaded. Only
        # that idempotent absence is safe to suppress; all other launchd failures
        # must remain visible to the operator.
        if [[ "$status" -ne 113 ]]; then
            return "$status"
        fi
    fi
}

# Address that reaches the configured bind host: loopback for a wildcard bind,
# and brackets around an IPv6 literal.
service_health_url() {
    local host="$service_host"
    case "$host" in
        0.0.0.0) host=127.0.0.1 ;;
        :: | "[::]") host="[::1]" ;;
        "["*) ;;
        *:*) host="[${host}]" ;;
    esac
    printf 'http://%s:%s/health' "$host" "$service_port"
}

# Process ID of the running launchd job; empty while launchd has none. Nested
# blocks of `launchctl print` are indented further than the job's own fields.
launchd_job_pid() {
    launchctl print "${service_domain}/${service_label}" 2>/dev/null |
        awk '/^\tpid = [0-9]+$/ { print $3 }'
}

# Process ID that Labby reports in its health response; empty for any other
# response. Fails when nothing answers with a success status.
health_pid() {
    curl --globoff --fail --silent --max-time 2 "$1" 2>/dev/null |
        LC_ALL=C sed -n 's/.*"pid":[[:space:]]*\([0-9][0-9]*\).*/\1/p' 2>/dev/null
}

# True when process $1 is $2 or runs below it. The npm launcher and other
# wrappers keep the server as a child of the process that launchd started.
runs_under() {
    local pid=$1 ancestor=$2
    while [[ "$pid" =~ ^[0-9]+$ && "$pid" -gt 1 ]]; do
        [[ "$pid" != "$ancestor" ]] || return 0
        pid=$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d '[:space:]') || return 1
    done
    return 1
}

wait_for_health() {
    local health_url
    local attempts="${LABBY_TEST_HEALTH_ATTEMPTS:-30}"
    local answering_pid job_pid answered=0
    # `_` cannot count here: Bash overwrites it after every command.
    local attempt
    health_url=$(service_health_url)
    for ((attempt=0; attempt<attempts; attempt++)); do
        answered=0
        if answering_pid=$(health_pid "$health_url"); then
            answered=1
            job_pid=$(launchd_job_pid) || job_pid=""
            # A success status alone can come from another program on this port.
            if [[ -n "$job_pid" ]] && runs_under "$answering_pid" "$job_pid"; then
                return 0
            fi
        fi
        sleep 1
    done
    if [[ "$answered" -eq 1 ]]; then
        echo "error: ${health_url} is answered by another process, not by ${service_domain}/${service_label}" >&2
        echo "stop the program that uses port ${service_port} or set LABBY_SERVICE_PORT; see ${state_dir}/serve.error.log" >&2
    else
        echo "error: Labby did not become healthy at ${health_url}" >&2
    fi
    return 1
}

restore_install_state() {
    local previous_plist=$1
    local was_loaded=$2
    local rollback_failed=0

    if launchctl print "${service_domain}/${service_label}" >/dev/null 2>&1; then
        launchctl bootout "${service_domain}/${service_label}" || rollback_failed=1
    fi
    if [[ -n "$previous_plist" ]]; then
        install -m 644 "$previous_plist" "$plist_path" || rollback_failed=1
    else
        rm -f "$plist_path" || rollback_failed=1
    fi
    if [[ "$was_loaded" -eq 1 ]]; then
        launchctl bootstrap "$service_domain" "$plist_path" || rollback_failed=1
        launchctl kickstart -k "${service_domain}/${service_label}" || rollback_failed=1
    fi
    return "$rollback_failed"
}

install_service() {
    if [[ ! -x "$binary_path" ]]; then
        echo "error: Labby binary not found or not executable: $binary_path" >&2
        echo "run 'just macos-service-install' after building the repository" >&2
        exit 1
    fi

    if [[ "$service_auto_update" != 0 && "$service_auto_update" != 1 ]]; then
        echo "error: LABBY_SERVICE_AUTO_UPDATE must be 0 or 1" >&2
        return 1
    fi
    if [[ "$service_stage_updates" != 0 && "$service_stage_updates" != 1 ]]; then
        echo "error: LABBY_SERVICE_STAGE_UPDATES must be 0 or 1" >&2
        return 1
    fi
    if [[ "$service_stage_updates" == 1 && "$service_auto_update" != 1 ]]; then
        echo "error: LABBY_SERVICE_STAGE_UPDATES=1 requires LABBY_SERVICE_AUTO_UPDATE=1" >&2
        return 1
    fi

    local previous_plist=""
    local was_loaded=0
    local status
    if [[ -f "$plist_path" ]]; then
        previous_plist=$(mktemp "${plist_path}.backup.XXXXXX")
        cp -p "$plist_path" "$previous_plist"
    fi
    if launchctl print "${service_domain}/${service_label}" >/dev/null 2>&1; then
        was_loaded=1
    else
        status=$?
        if [[ "$status" -ne 113 ]]; then
            rm -f "$previous_plist"
            return "$status"
        fi
    fi

    stop_loaded_service || { status=$?; rm -f "$previous_plist"; return "$status"; }
    write_plist || {
        status=$?
        restore_install_state "$previous_plist" "$was_loaded" || echo "error: failed to restore prior macOS service state" >&2
        rm -f "$previous_plist"
        return "$status"
    }
    launchctl bootstrap "$service_domain" "$plist_path" || {
        status=$?
        restore_install_state "$previous_plist" "$was_loaded" || echo "error: failed to restore prior macOS service state" >&2
        rm -f "$previous_plist"
        return "$status"
    }
    launchctl kickstart -k "${service_domain}/${service_label}" || {
        status=$?
        restore_install_state "$previous_plist" "$was_loaded" || echo "error: failed to restore prior macOS service state" >&2
        rm -f "$previous_plist"
        return "$status"
    }
    wait_for_health || {
        status=$?
        restore_install_state "$previous_plist" "$was_loaded" || echo "error: failed to restore prior macOS service state" >&2
        rm -f "$previous_plist"
        return "$status"
    }
    if [[ "$service_auto_update" == 1 ]]; then
        # Only retire the standalone job after the combined server is healthy.
        if "$binary_path" update --auto-update disable; then
            :
        else
            status=$?
            restore_install_state "$previous_plist" "$was_loaded" || echo "error: failed to restore prior macOS service state" >&2
            rm -f "$previous_plist"
            return "$status"
        fi
    fi
    rm -f "$previous_plist"
    echo "Labby macOS service is running: ${service_domain}/${service_label}"
    echo "health: $(service_health_url)"
}

restart_service() {
    if [[ ! -f "$plist_path" ]]; then
        echo "error: LaunchAgent is not installed: $plist_path" >&2
        echo "run 'just macos-service-install' first" >&2
        exit 1
    fi

    # The restarted server listens where the LaunchAgent says, not where this
    # environment would install it.
    local installed_host installed_port
    installed_host=$(installed_argument --host) || installed_host=""
    installed_port=$(installed_argument --port) || installed_port=""
    service_host="${installed_host:-$service_host}"
    service_port="${installed_port:-$service_port}"

    if launchctl print "${service_domain}/${service_label}" >/dev/null 2>&1; then
        :
    else
        local status=$?
        if [[ "$status" -ne 113 ]]; then
            return "$status"
        fi
        launchctl bootstrap "$service_domain" "$plist_path"
    fi
    launchctl kickstart -k "${service_domain}/${service_label}"
    wait_for_health
    echo "Labby macOS service restarted: ${service_domain}/${service_label}"
}

status_service() {
    if launchctl print "${service_domain}/${service_label}"; then
        return 0
    else
        local status=$?
        if [[ "$status" -ne 113 ]]; then
            return "$status"
        fi
        echo "Labby macOS service is not loaded: ${service_domain}/${service_label}" >&2
        return 1
    fi
}

uninstall_service() {
    stop_loaded_service
    rm -f "$plist_path"
    echo "Labby macOS service removed: ${service_domain}/${service_label}"
}

require_macos
validate_service_paths

case "${1:-}" in
    install) install_service ;;
    restart) restart_service ;;
    status) status_service ;;
    uninstall) uninstall_service ;;
    -h|--help) usage ;;
    *) usage >&2; exit 2 ;;
esac
