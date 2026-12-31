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
expect 'a version that is not one' 1 $'error unsupported *' install '1;id' dev true ask ask
expect 'no such channel' 1 $'error unsupported *' install 1.2.3 nightly true ask ask
expect 'invalid ACP choice' 1 $'error unsupported *' install 1.2.3 dev maybe ask ask
expect 'a digest that is not one' 1 $'error unsupported *' install 1.2.3 dev true '$(id)' ask
expect 'another that is not one' 1 $'error unsupported *' install 1.2.3 dev true ask ''
MACHINE=riscv64 expect 'a machine without a build' 1 $'step checking\nerror unsupported Labby has no build *' install 1.2.3 dev true ask ask
HOME=/usr expect 'a home Labby refuses' 1 $'step checking\nerror unsupported Labby does not keep its data below *' install 1.2.3 dev true ask ask
[ ! -e "$device" ] || fail 'a refused install left files'

if [ -d /run/systemd/system ]; then
    # It says what it lacks and changes nothing.
    expect 'a device with nothing' 0 $'step checking\nwants linux-x64 labby kit' install 1.2.3 dev true ask ask
    MACHINE=aarch64 expect 'one the caller has a kit for' 0 $'step checking\nwants linux-arm64 labby' install 1.2.3 dev true ask fetch
    [ ! -e "$device" ] || fail 'a question left files'
fi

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
expect 'a device that has it all' 0 $'step checking\nstep labby\nstep node\nstep adapters\n*\nready 1.2.3 8770 *' install 1.2.3 dev true ask ask
expect 'another version' 0 $'step checking\nwants linux-x64 labby' install 1.2.4 dev true ask ask
echo older >"$device/adapters/.installed"
expect 'older adapters' 0 $'step checking\nwants linux-x64 kit' install 1.2.3 dev true ask ask
rm -f "$root/running" "$root/starts" "$unit"
rm -rf "${device:?}"
put_programs
mv "$device/bin/labby" "$root/labby"
tool "$device/bin/labby" <<'STUB'
[ "$1" = --version ] && echo 'labby 1.2.3' && exit
exit 2
STUB
expect 'a release without the agent host' 1 $'step checking\nstep labby\nunreleased linux-x64' install 1.2.3 dev true fetch fetch
expect 'the same when asked' 0 $'step checking\nwants linux-x64 labby' install 1.2.3 dev true ask ask
rm "$device/bin/labby"
# The gateway sends its installer ahead of the script.
with_installer() {
    { printf 'labby_installer() { echo "exit %s"; }\n' "$1"; cat "$setup"; } >"$root/setup.sh"
}
setup=$script script=$root/setup.sh
with_installer 3
expect 'a program that does not run here' 1 $'step checking\nstep labby\nerror unsupported Labby 1.2.3 does not run on the device; *' install 1.2.3 dev true fetch ask
cp "$root/labby" "$device/.sent-labby"
expect 'a program from the gateway that does not run here' 1 $'step checking\nstep labby\nunusable linux-x64' install 1.2.3 dev true "$(sha256sum "$root/labby" | cut -d ' ' -f 1)" ask
with_installer 1
expect 'a failed installer' 1 $'step checking\nstep labby\nerror download_failed Labby 1.2.3 could not be installed. *' install 1.2.3 dev true fetch ask
with_installer 4
expect 'a version that was never released' 1 $'step checking\nstep labby\nunreleased linux-x64' install 1.2.3 dev true fetch ask

# An installer that installs the program it is given, or else a release without
# the agent host.
cat >"$root/installer" <<'STUB'
[ -z "${LABBY_INSTALL_DOWNLOAD_TO:-}" ] || { echo "$LABBY_INSTALL_VERSION $LABBY_INSTALL_CHANNEL $LABBY_INSTALL_TARGET" >"$LABBY_INSTALL_DOWNLOAD_TO"; exit; }
echo "$LABBY_INSTALL_VERSION $LABBY_INSTALL_CHANNEL ${LABBY_INSTALL_LOCAL_SHA256:-none}" >>"$ROOT/installs"
if [ -n "${LABBY_INSTALL_LOCAL_BINARY:-}" ]; then
    install -m 755 "$LABBY_INSTALL_LOCAL_BINARY" "$LABBY_INSTALL_DIR/labby"
else
    printf '#!/bin/sh\n[ "$1" = --version ] && echo labby 1.2.2 && exit\nexit 2\n' >"$LABBY_INSTALL_DIR/labby"
    chmod 755 "$LABBY_INSTALL_DIR/labby"
fi
STUB
{ echo 'labby_installer() { /bin/cat "$ROOT/installer"; }'; cat "$setup"; } >"$root/setup.sh"
expect 'the last release, without the agent host' 1 $'step checking\nstep labby\nerror unsupported The last release of Labby has no agent host*' install latest dev true fetch ask
sent="$device/.sent-labby"
digest_of() { sha256sum "$1" | cut -d ' ' -f 1; }
digest=$(digest_of "$root/labby")
expect 'a program that was never sent' 1 $'step checking\nstep labby\nerror download_failed Labby 1.2.3 did not arrive whole *' install 1.2.3 dev true "$digest" ask
head -c 20 "$root/labby" >"$sent"
expect 'a program that was cut off' 1 $'step checking\nstep labby\nerror download_failed Labby 1.2.3 did not arrive whole *' install 1.2.3 dev true "$digest" ask
[ ! -e "$sent" ] || fail 'a program that was cut off stayed'
[ "$(cat "$root/installs")" = 'latest dev none' ] || fail 'a program that did not arrive was installed'
echo inst_1 >"$device/installation-id"
cp "$root/labby" "$sent"
expect 'the program of the Labby that adds it' 0 $'step checking\nstep labby\n*\nready 1.2.3 8770 inst_1 *' install 1.2.3 dev true "$digest" ask
[ "$(tail -n 1 "$root/installs")" = "v1.2.3 dev $digest" ] || fail 'the program that was sent was not installed'
[ ! -e "$sent" ] || fail 'the program that was sent stayed'
# It is there now, so neither way has anything left to fetch.
expect 'the same program again' 0 $'step checking\n*\nready 1.2.3 *' install 1.2.3 dev true "$digest" ask
expect 'its version again' 0 $'step checking\n*\nready 1.2.3 *' install 1.2.3 dev true fetch fetch
[ "$(wc -l <"$root/installs")" -eq 2 ] || fail 'a program that is there was installed again'

# A kit, made of what the downloads would have left: nothing here can download.
kit="$root/kit"
modules="$kit/adapters/node_modules"
tool "$kit/node/bin/node" <<STUB
[ "\$1" = --version ] && echo $node || echo 8770
STUB
tool "$modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude" <<<'echo claude'
tool "$modules/.bin/codex" <<<'echo codex'
tar -czf "$root/kit.tar.gz" -C "$kit" node adapters
kit_digest=$(digest_of "$root/kit.tar.gz")
rm -rf "$device/node" "$device/adapters"
head -c 100 "$root/kit.tar.gz" >"$device/.sent-kit"
expect 'a kit that was cut off' 1 $'*step node\nerror download_failed Node.js, Claude and Codex did not arrive whole *' install 1.2.3 dev true ask "$kit_digest"
[ ! -e "$device/.sent-kit" ] && [ ! -e "$device/node" ] || fail 'a kit that was cut off stayed or was used'
cp "$root/kit.tar.gz" "$device/.sent-kit"
expect 'a kit' 0 $'step checking\nstep labby\nstep node\nstep adapters\n*\nready 1.2.3 *' install 1.2.3 dev true ask "$kit_digest"
[ "$("$device/bin/claude") $("$device/bin/codex")" = 'claude codex' ] || fail 'the programs of the kit are not on the PATH of the service'
[ ! -e "$device/.sent-kit" ] || fail 'the kit stayed'
for left in "$device"/.setup.*; do [ ! -e "$left" ] || fail "a setup left $left"; done
expect 'nothing is wanted now' 0 $'step checking\n*\nready 1.2.3 *' install 1.2.3 dev true ask ask
: >"$sent"
: >"$device/.sent-kit"
expect 'remove what was sent' 0 absent remove
[ ! -e "$sent" ] && [ ! -e "$device/.sent-kit" ] || fail 'remove left what was sent'

# What the gateway has this script do on its own machine.
expect 'a release for another system' 0 '' release v1.2.3 dev darwin-arm64 "$root/mac-labby"
[ "$(cat "$root/mac-labby")" = 'v1.2.3 dev aarch64-apple-darwin' ] || fail 'another release was downloaded'
expect 'no such system' 1 'error unsupported *' release v1.2.3 dev plan9-x64 "$root/none"
expect 'no kit for it' 1 'error unsupported *' kit plan9-x64 "$root/none"
MACHINE=riscv64 expect 'a gateway that has no Node.js' 1 'error unsupported this Labby runs on Linux on riscv64*' kit linux-x64 "$root/none"
tool "$root/tools/df" <<<'printf "x\nx 1 1 1000 1%% /\n"'
expect 'a gateway with a full disk' 1 'error download_failed this Labby has less than *' kit linux-x64 "$root/none"
rm "$root/tools/df"
expect 'a gateway that is offline' 1 'error download_failed Node.js * Check that this Labby reaches nodejs.org *' kit linux-x64 "$root/none"
[ ! -e "$root/none" ] && [ ! -e "$root/none.part" ] || fail 'a kit that was not made left files'
with_installer 4
expect 'no such release' 1 'unreleased darwin-arm64' release v1.2.3 dev darwin-arm64 "$root/none"
script=$setup
rm -rf "${device:?}" "$root/starts" "$root/running" "$unit"
put_programs

echo inst_1 >"$device/installation-id"
ready="ready 1.2.3 8770 inst_1 $device"
steps=$'step checking\nstep labby\nstep node\nstep adapters\nstep service'
expect 'install' 0 "$steps"$'\nstep starting\n'"$ready" install 1.2.3 dev false ask ask
grep -qx 'acp_v2 = false' "$device/config.toml" || fail 'the main ACP preference was lost'
grep -q '^ExecStart=.* --host 127.0.0.1 --port 8770 ' "$unit" || fail 'the service does not listen on loopback alone'
expect 'token' 0 'token made-up' token "$device" 8770
echo 12345 >"$root/holder"
expect 'another user has the port' 1 'error not_ready *' token "$device" 8770
rm "$root/holder"
expect 'install again' 0 "$steps"$'\n'"$ready" install 1.2.3 dev true ask ask
grep -qx 'acp_v2 = false' "$device/config.toml" || fail 'reinstall overwrote an existing preference'
[ "$(wc -l <"$root/starts")" -eq 1 ] || fail 'a repeated install restarted the service'
[ "$(grep -c '^\[agent_host\.' "$device/config.toml")" = 2 ] || fail 'a repeated install wrote the agents again'

: >"$device/.setup-pending"
expect 'an install that was cut off' 0 "$steps"$'\nstep starting\n'"$ready" install 1.2.3 dev true ask ask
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
expect 'their own gateway' 0 $'step checking\nready * 8765 - '"$HOME/.labby" install 1.2.3 dev true ask ask
expect 'remove beside it' 0 absent remove
[ -f "$HOME/.labby/.env" ] && [ ! -e "$device/bin" ] || fail 'their own gateway was touched'
echo 'device-setup: ok'
