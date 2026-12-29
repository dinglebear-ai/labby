#!/bin/sh
# Set up Labby on this machine for the Labby that signed in here over SSH.
#
#   ssh HOST sh -s -- install VERSION CHANNEL ACP_V2 [SHA256]
#   ssh HOST sh -s -- token LABBY_HOME PORT
#   ssh HOST sh -s -- remove
#
# with this on standard input. For `install` the caller puts a function
# `labby_installer` before it, which prints its own scripts/install.sh. With
# SHA256 it installs the program with that digest, which the caller put in
# ~/.labby-device/.sent-labby, in place of a release.
#
# It runs as the SSH user and never uses sudo. Everything it installs is in
# ~/.labby-device, next to the chats and accounts, which `remove` keeps, plus
# one user service. docs/design/AGENT_HOST_DEVICES.md has the output lines.

set -eu
umask 077

NAME=labby-device
DIR="${HOME:?}/.$NAME"
LABEL="ai.dinglebear.$NAME"
UNIT="$HOME/.config/systemd/user/$NAME.service"
PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
LABBY="$DIR/bin/labby"
NODE="$DIR/node/bin/node"
ADAPTERS="$DIR/adapters/node_modules"
# There from the first change until the restart that takes it up, so a run that
# stopped between the two is finished by the next.
PENDING="$DIR/.setup-pending"
SENT="$DIR/.sent-labby"

# The digests are those of https://nodejs.org/dist/VERSION/SHASUMS256.txt.
NODE_VERSION=v24.24.0
CLAUDE_ACP=@agentclientprotocol/claude-agent-acp@0.119.2
CODEX_ACP=@agentclientprotocol/codex-acp@2.18.0
# What they depend on is taken as it was then. Move it with the versions.
NPM_BEFORE=2026-12-25

# The caller reads descriptor 3; whatever else is printed goes to its log.
tell() { printf '%s\n' "$*" >&3; }
stop() { tell "error $*"; exit 1; }

fetch() {
    curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --connect-timeout 10 --max-time 600 --retry 3 -o "$2" "$1"
}

# digest_is FILE SHA256
digest_is() {
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "$1")
    else
        actual=$(shasum -a 256 "$1")
    fi
    [ "${actual%% *}" = "$2" ]
}

env_value() {
    [ -f "$1/.env" ] || return 0
    sed -n "s/^$2=//p" "$1/.env" | tail -n 1 | tr -d "\"'"
}

port_of() {
    port=$(env_value "$1" LABBY_MCP_HTTP_PORT)
    case "$port" in '' | *[!0-9]*) port=8765 ;; esac
    printf '%s\n' "$port"
}

# Whether this user's own program, and nobody else's, listens on this port:
# another user here could take it while Labby is down, and be sent the token.
mine() {
    if [ "$OS" = Darwin ]; then
        [ -n "$(lsof -nP -a -u "$(id -u)" -iTCP:"$1" -sTCP:LISTEN -t 2>/dev/null)" ]
        return
    fi
    cat /proc/net/tcp /proc/net/tcp6 2>/dev/null |
        awk -v port="$(printf ':%04X' "$1")" -v uid="$(id -u)" '
            $4 == "0A" && substr($2, length($2) - 4) == port { if ($8 == uid) mine = 1; else other = 1 }
            END { exit !(mine && !other) }'
}

# Whether the Labby with this home answers with its agent host on. A plain GET
# of the WebSocket's address is refused as one (400, 426) only where the host
# is there and the token is right. The token goes in on standard input.
answers() {
    token=$(env_value "$1" LABBY_MCP_HTTP_TOKEN)
    [ -n "$token" ] && mine "$(port_of "$1")" || return 1
    code=$(printf 'header = "Authorization: Bearer %s"\n' "$token" |
        curl -q -s --noproxy '*' --max-time 5 -K - -o /dev/null -w '%{http_code}' "http://127.0.0.1:$(port_of "$1")/v1/agent-host") || return 1
    [ "$code" = 400 ] || [ "$code" = 426 ]
}

# ready HOME PROGRAM
ready() {
    version=$("$2" --version 2>/dev/null) || version=
    version=${version##* }
    id=$(tr -cd 'A-Za-z0-9_-' <"$1/installation-id" 2>/dev/null) || id=
    tell "ready ${version:-unknown} $(port_of "$1") ${id:--} $1"
}

# Report a Labby of this user's own that has an agent host, if one answers.
own_labby() {
    home=${LABBY_HOME:-$HOME/.labby}
    if answers "$home"; then
        program=$(command -v labby) || program="$HOME/.local/bin/labby"
        ready "$home" "$program"
        return 0
    fi
    [ "$OS" = Darwin ] || return 1
    # Such as the one VML installs, with a home of its own.
    for plist in "$HOME/Library/LaunchAgents"/*.plist; do
        [ -f "$plist" ] && [ "$plist" != "$PLIST" ] || continue
        home=$(plutil -extract EnvironmentVariables.LABBY_HOME raw -o - "$plist" 2>/dev/null) || continue
        answers "$home" || continue
        program=$(plutil -extract ProgramArguments.0 raw -o - "$plist" 2>/dev/null) || program=labby
        ready "$home" "$program"
        return 0
    done
    return 1
}

# Whether `install` made something here, finished or not.
installed() { [ -f "$UNIT" ] || [ -f "$PLIST" ] || [ -f "$PENDING" ]; }

# A run whose connection dropped can still be at work. What a dead one left goes.
one_at_a_time() {
    for left in "${DIR:?}"/.setup.*; do
        [ -d "$left" ] || continue
        case "$(ps -o args= -p "${left##*.}" 2>/dev/null)" in
            *" install "*) stop "service_failed an earlier setup is still running on the device; try again in a few minutes" ;;
        esac
        rm -rf "$left"
    done
}

running() {
    case "$OS" in
        Linux) systemctl --user is-active --quiet "$NAME.service" ;;
        Darwin) launchctl print "gui/$(id -u)/$LABEL" >/dev/null 2>&1 ;;
    esac
}

check_machine() {
    # The path goes into TOML, a unit file and a property list as it is.
    case "$HOME" in
        [!/]* | *[!A-Za-z0-9._/@+-]*) stop "unsupported the home directory's path has characters Labby's service files cannot hold" ;;
    esac
    # Labby itself keeps no data below these (path_safety.rs).
    home=$(cd "$HOME" && pwd -P) || home=$HOME
    case "$home/" in
        /etc/* | /usr/* | /var/* | /run/* | /root/* | /opt/* | /srv/* | /app/* | /data/* | /config/* | /mnt/* | /media/* | /storage/*)
            stop "unsupported Labby does not keep its data below $home, the home directory of $(id -un); sign in over SSH as a user with a home in /home" ;;
    esac
    case "$OS/$(uname -m)" in
        Linux/x86_64) platform=linux-x64 node_digest=dde10a3a9dc4b3a942ecd0aef322dd9ed3ad869eebe7988cfba8101efd6ea937 ;;
        Linux/aarch64 | Linux/arm64) platform=linux-arm64 node_digest=b6f6681e3560e4d61ffbcd6686e25640624276f4b6b28015647bbeee0fb9a5a8 ;;
        Darwin/arm64) platform=darwin-arm64 node_digest=a729e07b7a04780eaf657544ab0a6d6c25a64a06f835cbc4caf50d9fe4126e14 ;;
        *) stop "unsupported Labby has no build for $OS on $(uname -m)" ;;
    esac
    for tool in curl tar gzip awk; do
        command -v "$tool" >/dev/null 2>&1 || stop "missing_tool $tool is not installed on the device; an administrator has to install it"
    done
    if [ "$OS" = Darwin ]; then
        launchctl print "gui/$(id -u)" >/dev/null 2>&1 ||
            stop "service_failed macOS runs a user's service only while that user is logged in on the Mac itself; log in there as $(id -un) and add the device again"
        return
    fi
    [ -d /run/systemd/system ] || stop "unsupported the device does not run systemd, which keeps Labby running"
    stay_after_logout
}

# A user's services run without a login, and from boot, only while the user
# lingers. logind lets users turn that on for themselves where polkit runs.
stay_after_logout() {
    user=$(id -un)
    if [ ! -e "/var/lib/systemd/linger/$user" ]; then
        loginctl --no-ask-password enable-linger ||
            stop "service_failed the device does not let $user keep a service running after logout; an administrator has to run: sudo loginctl enable-linger $user"
    fi
    tries=0
    until systemctl --user show-environment >/dev/null 2>&1; do
        tries=$((tries + 1))
        [ "$tries" -lt 20 ] || stop "service_failed systemd's user manager for $user did not start"
        sleep 1
    done
}

# No release will do. The caller knows whether its own program runs here.
unreleased() { tell "unreleased $OS $(uname -m)"; exit 1; }

# install_labby VERSION CHANNEL [SHA256]: VERSION can be `latest`.
install_labby() {
    program=
    case "$1" in
        latest) release=latest what="The last release of Labby" ;;
        *) release="v${1#v}" what="Labby ${1#v}" ;;
    esac
    needs="reaches github.com and has 1.3 GB of free space"
    if [ -n "${3:-}" ]; then
        ! digest_is "$LABBY" "$3" || return 0
        program="$TMP/labby"
        digest_is "$program" "$3" || stop "download_failed $what did not arrive whole from the Labby you are adding it from; try again"
        needs="has 1.3 GB of free space"
    elif [ "$("$LABBY" --version 2>/dev/null)" = "labby ${1#v}" ]; then
        return 0
    fi
    : >"$PENDING"
    installer="$TMP/labby-install.sh"
    # It checks what it downloads against the provenance GitHub signed.
    labby_installer >"$installer" || stop "download_failed the installer of Labby did not arrive"
    status=0
    LABBY_INSTALL_DIR="$DIR/bin" LABBY_INSTALL_VERSION="$release" LABBY_INSTALL_CHANNEL="$2" LABBY_INSTALL_NO_SETUP=1 \
        LABBY_INSTALL_LOCAL_BINARY="$program" LABBY_INSTALL_LOCAL_SHA256="${3:-}" sh "$installer" || status=$?
    case "$status" in
        0) ;;
        # The installer runs the program before it activates it.
        3) stop "unsupported $what does not run on the device; its system libraries may be too old" ;;
        4) unreleased ;;
        *) stop "download_failed $what could not be installed. Check that the device $needs, then try again; the log of the Labby you are adding it from says more" ;;
    esac
    rm -f "$TMP/labby"
}

install_node() {
    [ "$("$NODE" --version 2>/dev/null)" != "$NODE_VERSION" ] || return 0
    : >"$PENDING"
    archive="node-$NODE_VERSION-$platform"
    fetch "https://nodejs.org/dist/$NODE_VERSION/$archive.tar.gz" "$TMP/node.tar.gz" ||
        stop "download_failed Node.js $NODE_VERSION could not be downloaded. Check that the device reaches nodejs.org and has 1.3 GB of free space, then try again"
    digest_is "$TMP/node.tar.gz" "$node_digest" || stop "download_failed Node.js $NODE_VERSION does not match its checksum"
    tar -xzf "$TMP/node.tar.gz" -C "$TMP" || stop "download_failed Node.js $NODE_VERSION could not be unpacked. Check that the device has 1.3 GB of free space, then try again"
    rm -rf "${DIR:?}/node"
    mv "$TMP/$archive" "$DIR/node"
    "$NODE" --version >/dev/null || stop "unsupported Node.js $NODE_VERSION does not run on the device; its system libraries may be too old"
}

install_adapters() {
    wanted="$CLAUDE_ACP $CODEX_ACP"
    if [ "$(cat "$DIR/adapters/.installed" 2>/dev/null)" != "$wanted" ]; then
        : >"$PENDING"
        PATH="$DIR/node/bin:$PATH" npm_config_cache="$TMP/npm" "$DIR/node/bin/npm" install --prefix "$DIR/adapters" \
            --engine-strict --ignore-scripts --no-audit --no-fund --no-update-notifier --before "$NPM_BEFORE" "$CLAUDE_ACP" "$CODEX_ACP" ||
            stop "download_failed the Claude and Codex adapters could not be installed. Check that the device reaches registry.npmjs.org and has 1.3 GB of free space, then try again; the log of the Labby you are adding it from says more"
        # Signing in runs `claude` and `codex` from the service's PATH.
        ln -sf "$ADAPTERS/@anthropic-ai/claude-agent-sdk-$platform/claude" "$DIR/bin/claude"
        ln -sf "$ADAPTERS/.bin/codex" "$DIR/bin/codex"
        ln -sf "$NODE" "$DIR/bin/node"
        { "$DIR/bin/claude" --version && PATH="$DIR/bin:$PATH" "$DIR/bin/codex" --version; } ||
            stop "unsupported the Claude and Codex programs do not run on the device; the log of the Labby you are adding it from says why"
        printf '%s\n' "$wanted" >"$DIR/adapters/.installed"
    fi
    for agent in claude:claude-agent-acp codex:codex-acp; do
        ! grep -qs "^\[agent_host\.${agent%%:*}\]" "$DIR/config.toml" || continue
        : >"$PENDING"
        printf '\n[agent_host.%s]\ncommand = "%s"\nargs = ["%s"]\n' "${agent%%:*}" "$NODE" "$ADAPTERS/.bin/${agent#*:}" >>"$DIR/config.toml"
    done
}

# The port the running service has, or the first free one.
pick_port() {
    port=$(env_value "$DIR" LABBY_MCP_HTTP_PORT)
    if [ -n "$port" ] && running; then
        printf '%s\n' "$port"
        return
    fi
    "$NODE" -e '
        const net = require("node:net");
        const attempt = (port) => net.createServer()
            .on("error", () => port < 65535 ? attempt(port + 1) : process.exit(1))
            .listen(port, "127.0.0.1", function () { this.close(() => console.log(port)); });
        attempt(Number(process.argv[1]));' "${port:-8766}"
}

write_unit() {
    mkdir -p "${UNIT%/*}"
    cat >"$TMP/unit" <<UNIT_END
[Unit]
Description=Labby on this machine, for chats opened from another Labby
StartLimitIntervalSec=0

[Service]
ExecStart=$LABBY serve --host 127.0.0.1 --port $1 --log-level info
WorkingDirectory=$DIR
Environment=LABBY_HOME=$DIR
Environment=PATH=$service_path
Restart=always
RestartSec=5
KillSignal=SIGINT

[Install]
WantedBy=default.target
UNIT_END
    ! cmp -s "$TMP/unit" "$UNIT" || return 0
    : >"$PENDING"
    cat "$TMP/unit" >"$UNIT"
}

start_service() {
    # This login's own LABBY_ settings are for another Labby.
    for name in $(env | sed -n 's/^\(LABBY_[A-Z0-9_]*\)=.*/\1/p'); do unset "$name"; done
    export LABBY_HOME="$DIR"
    # What this script brings comes last, so a person's own programs win.
    service_path="$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:$DIR/bin"
    port=$(pick_port) || stop "service_failed no free port was found for Labby"
    [ "$OS" = Darwin ] || write_unit "$port"
    [ -e "$PENDING" ] || ! answers "$DIR" || return 0
    if [ "$OS" = Darwin ]; then
        tell step starting
        PATH="$service_path" LABBY_LAUNCHD_LABEL="$LABEL" "$LABBY" setup --role server --deployment native \
            --no-input --no-browser --auth bearer --oauth none --port "$port" ||
            stop "service_failed the macOS service could not be installed; the log of the Labby you are adding it from says why"
        return
    fi
    { systemctl --user daemon-reload && systemctl --user stop "$NAME.service" &&
        "$LABBY" setup --role server --config-only --no-input --auth bearer --oauth none --port "$port" &&
        "$LABBY" setup --bootstrap-static-owner && systemctl --user enable "$NAME.service"; } ||
        stop "service_failed the systemd user service could not be set up; the log of the Labby you are adding it from says why"
    tell step starting
    systemctl --user start "$NAME.service" || stop "service_failed the systemd user service did not start; the log of the Labby you are adding it from says why"
}

install() {
    case "$1" in '' | *[!0-9A-Za-z.-]*) stop "unsupported that is not a version of Labby" ;; esac
    case "$2" in stable | dev) ;; *) stop "unsupported the channel must be stable or dev" ;; esac
    case "$3" in true | false) ;; *) stop "unsupported acp_v2 must be true or false" ;; esac
    case "${4:-}" in *[!0-9a-f]*) stop "unsupported that is not a SHA-256 digest" ;; esac
    tell step checking
    if ! installed && own_labby; then return; fi
    check_machine
    mkdir -p "$DIR/bin"
    # Beside what it becomes, so a move is a rename. Holds only downloads.
    one_at_a_time
    TMP="$DIR/.setup.$$"
    mkdir "$TMP"
    trap 'rm -rf "${TMP:?}"' EXIT
    trap 'exit 1' HUP INT TERM
    # Here or gone, also when it is of an earlier try.
    [ ! -e "$SENT" ] || mv "$SENT" "$TMP/labby"
    tell step labby
    install_labby "$1" "$2" "${4:-}"
    if ! "$LABBY" auth account --help >/dev/null 2>&1; then
        # The caller has one, so it is a newer build than the release of its version.
        [ "$1" = latest ] || [ -n "${4:-}" ] || unreleased
        stop "unsupported $what has no agent host, which chats on a device need. Update the Labby you are adding it from to a release that has the agent host, then try again"
    fi
    tell step node
    install_node
    tell step adapters
    if [ ! -e "$DIR/config.toml" ]; then
        printf '[agent_host]\nacp_v2 = %s\n' "$3" >"$DIR/config.toml"
    fi
    install_adapters
    tell step service
    start_service
    tries=0
    until answers "$DIR"; do
        tries=$((tries + 1))
        if [ "$tries" -ge 60 ]; then
            if [ "$OS" = Darwin ]; then tail -n 30 "$DIR/serve.error.log"; else journalctl --user -u "$NAME.service" -n 30 --no-pager; fi || :
            stop "not_ready Labby is installed but did not answer within a minute; the log of the Labby you are adding it from says why"
        fi
        sleep 1
    done
    rm -f "$PENDING"
    ready "$DIR" "$LABBY"
}

# token HOME PORT: the token of the Labby there, for one connection to it.
token() {
    mine "$2" || stop "not_ready Labby does not listen on port $2 of the device; it may be restarting"
    tell "token $(env_value "$1" LABBY_MCP_HTTP_TOKEN)"
}

remove() {
    one_at_a_time
    if [ -f "$UNIT" ]; then
        systemctl --user disable --now "$NAME.service" || stop "service_failed the systemd user service could not be stopped"
        rm -f "$UNIT"
        systemctl --user daemon-reload || :
    fi
    if [ -f "$PLIST" ]; then
        ! running || launchctl bootout "gui/$(id -u)/$LABEL" || stop "service_failed the macOS service could not be stopped"
        rm -f "$PLIST"
    fi
    rm -rf "${DIR:?}/bin" "${DIR:?}/node" "${DIR:?}/adapters"
    rm -f "$PENDING" "$SENT"
    tell absent
}

main() {
    exec 3>&1 1>&2
    OS=$(uname -s)
    # Not every SSH login gets it, and `systemctl --user` needs it.
    export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
    case "${1:-} $#" in
        'install 4' | 'install 5') install "$2" "$3" "$4" "${5:-}" ;;
        'token 3') token "$2" "$3" ;;
        'remove 1') remove ;;
        *)
            echo "usage: device-setup.sh install VERSION CHANNEL ACP_V2 [SHA256] | token LABBY_HOME PORT | remove"
            exit 2
            ;;
    esac
}

# The shell reads this script from standard input: nothing it starts may read
# on from there, and nothing runs until all of it has arrived.
main "$@" </dev/null
