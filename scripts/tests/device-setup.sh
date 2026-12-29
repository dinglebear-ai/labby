#!/usr/bin/env bash
# scripts/device-setup.sh with stand-ins for the machine around it: nothing is
# downloaded and no real service is touched.
set -euo pipefail

script=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/device-setup.sh
root=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "${root:?}"' EXIT

fail() {
    echo "FAIL: $*" >&2
    cat "$root/log" >&2 || :
    exit 1
}

# expect CASE EXIT OUTPUT COMMAND...: the whole of standard output, and the exit status.
expect() {
    local name=$1 want_exit=$2 want=$3 got code=0
    shift 3
    got=$(env -i HOME="$HOME" PATH="$root/tools:/usr/bin:/bin:/usr/sbin:/sbin" ROOT="$root" MACHINE="${MACHINE:-x86_64}" \
        sh -s -- "$@" <"$script" 2>"$root/log") || code=$?
    [ "$code" = "$want_exit" ] || fail "$name: exit $code, not $want_exit: $got"
    # shellcheck disable=SC2053 # a pattern
    [[ "$got" == $want ]] || fail "$name: said: $got"
}

tool() {
    mkdir -p "${1%/*}"
    { echo '#!/bin/sh'; cat; } >"$1"
    chmod +x "$1"
}

HOME="$root/home"
device="$HOME/.labby-device"
unit="$HOME/.config/systemd/user/labby-device.service"
mkdir -p "$HOME"
tool "$root/tools/uname" <<'STUB'
[ "$1" = -m ] && echo "$MACHINE" || echo Linux
STUB
# The gateway answers while its service runs.
tool "$root/tools/curl" <<'STUB'
cat >/dev/null
[ -e "$ROOT/running" ] && printf 426
STUB
# Port 8770 (2242) or 8765 (223D) is held by USER, this one unless a file says.
tool "$root/tools/cat" <<'STUB'
[ "${1:-}" = /proc/net/tcp ] || exec /bin/cat "$@"
[ -e "$ROOT/running" ] || exit 0
user=$(/bin/cat "$ROOT/holder" 2>/dev/null) || user=$(id -u)
for port in 2242 223D; do
    echo "   0: 0100007F:$port 00000000:0000 0A 00000000:00000000 00:00000000 00000000 $user 0 1 1"
done
STUB
tool "$root/tools/loginctl" </dev/null
tool "$root/tools/systemctl" <<'STUB'
case "$*" in
    *is-active*) [ -e "$ROOT/running" ] ;;
    *stop* | *disable*) rm -f "$ROOT/running" ;;
    *' start '*) echo start >>"$ROOT/starts"; : >"$ROOT/running" ;;
esac
STUB

expect 'nothing to remove' 0 absent remove
expect 'a version that is not one' 1 $'error unsupported *' install '1;id' dev true
expect 'no such channel' 1 $'error unsupported *' install 1.2.3 nightly true
expect 'invalid ACP choice' 1 $'error unsupported *' install 1.2.3 dev maybe
MACHINE=riscv64 expect 'a machine without a build' 1 $'step checking\nerror unsupported Labby has no build *' install 1.2.3 dev true
HOME=/usr expect 'a home Labby refuses' 1 $'step checking\nerror unsupported Labby does not keep its data below *' install 1.2.3 dev true
[ ! -e "$device" ] || fail 'a refused install left files'

if [ ! -d /run/systemd/system ]; then
    echo 'device-setup: the install cases need a machine with systemd; skipped'
    exit 0
fi

# What the downloads would have left.
claude=$(sed -n 's/^CLAUDE_ACP=//p' "$script")
codex=$(sed -n 's/^CODEX_ACP=//p' "$script")
node=$(sed -n 's/^NODE_VERSION=//p' "$script")
put_programs() {
    tool "$device/bin/labby" <<'STUB'
[ "$1" = --version ] && echo 'labby 1.2.3' && exit
[ "$2" = --role ] && echo LABBY_MCP_HTTP_PORT=8770 >"$LABBY_HOME/.env" && echo LABBY_MCP_HTTP_TOKEN=made-up >>"$LABBY_HOME/.env"
echo 'not for the caller'
STUB
    tool "$device/node/bin/node" <<STUB
[ "\$1" = --version ] && echo $node || echo 8770
STUB
    mkdir -p "$device/adapters"
    echo "$claude $codex" >"$device/adapters/.installed"
}
put_programs
mv "$device/bin/labby" "$root/labby"
tool "$device/bin/labby" <<'STUB'
[ "$1" = --version ] && echo 'labby 1.2.3' && exit
exit 2
STUB
expect 'a release without the agent host' 1 $'step checking\nstep labby\nerror unsupported Labby 1.2.3, as released, has no agent host*' install 1.2.3 dev true
rm "$device/bin/labby"
# The gateway sends its installer ahead of the script.
with_installer() {
    { printf 'labby_installer() { echo "exit %s"; }\n' "$1"; cat "$setup"; } >"$root/setup.sh"
}
setup=$script script=$root/setup.sh
with_installer 3
expect 'a program that does not run here' 1 $'step checking\nstep labby\nerror unsupported Labby 1.2.3 does not run on the device; *' install 1.2.3 dev true
with_installer 1
expect 'a failed installer' 1 $'step checking\nstep labby\nerror download_failed Labby 1.2.3 could not be installed. *' install 1.2.3 dev true
script=$setup
rm "$device/.setup-pending"
mv "$root/labby" "$device/bin/labby"

echo inst_1 >"$device/installation-id"
ready="ready 1.2.3 8770 inst_1 $device"
steps=$'step checking\nstep labby\nstep node\nstep adapters\nstep service'
expect 'install' 0 "$steps"$'\nstep starting\n'"$ready" install 1.2.3 dev false
grep -qx 'acp_v2 = false' "$device/config.toml" || fail 'the main ACP preference was lost'
grep -q '^ExecStart=.* --host 127.0.0.1 --port 8770 ' "$unit" || fail 'the service does not listen on loopback alone'
expect 'token' 0 'token made-up' token "$device" 8770
echo 12345 >"$root/holder"
expect 'another user has the port' 1 'error not_ready *' token "$device" 8770
rm "$root/holder"
expect 'install again' 0 "$steps"$'\n'"$ready" install 1.2.3 dev true
grep -qx 'acp_v2 = false' "$device/config.toml" || fail 'reinstall overwrote an existing preference'
[ "$(wc -l <"$root/starts")" -eq 1 ] || fail 'a repeated install restarted the service'
[ "$(grep -c '^\[agent_host\.' "$device/config.toml")" = 2 ] || fail 'a repeated install wrote the agents again'

: >"$device/.setup-pending"
expect 'an install that was cut off' 0 "$steps"$'\nstep starting\n'"$ready" install 1.2.3 dev true
rm "$root/running"
expect 'a stopped service' 1 'error not_ready *' token "$device" 8770

: >"$root/running"
expect 'remove' 0 absent remove
[ ! -e "$root/running" ] || fail 'remove left the service running'
[ ! -e "$unit" ] && [ ! -e "$device/bin" ] && [ ! -e "$device/node" ] && [ ! -e "$device/adapters" ] || fail 'remove left programs'
[ -f "$device/.env" ] && [ -f "$device/config.toml" ] || fail 'remove took the accounts and settings'

# The user's own gateway is reported and left alone.
mkdir -p "$HOME/.labby"
printf 'LABBY_MCP_HTTP_PORT=8765\nLABBY_MCP_HTTP_TOKEN=made-up\n' >"$HOME/.labby/.env"
: >"$root/running"
expect 'their own gateway' 0 $'step checking\nready * 8765 - '"$HOME/.labby" install 1.2.3 dev true
expect 'remove beside it' 0 absent remove
[ -f "$HOME/.labby/.env" ] && [ ! -e "$device/bin" ] || fail 'their own gateway was touched'
echo 'device-setup: ok'
