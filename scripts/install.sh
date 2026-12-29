#!/bin/sh
# Install labby — the Lab homelab control plane binary.
#
# Obtain the standalone script from the canonical repository over HTTPS, or
# independently verify its release checksum and provenance before running it.
# The reviewed script carries pinned verifier hashes; no account is needed for
# releases publishing public provenance bundles.
#
# Downloads the latest GitHub release archive for this platform, verifies its
# SHA-256, and installs the binary to ~/.local/bin/labby. When explicitly
# enabled with LABBY_ALLOW_SOURCE_FALLBACK=1, a release failure falls back to
# `cargo install --git` if a Rust toolchain is available.
#
# The shell layer owns verified binary bootstrap. Once activation succeeds it
# hands control to the Rust-owned `labby setup` flow so a single command can
# finish server/client onboarding without duplicating product logic in shell.
#
# Environment overrides:
#   LABBY_INSTALL_DIR     install directory       (default: ~/.local/bin)
#   LABBY_INSTALL_REPO    owner/repo to fetch     (default: dinglebear-ai/labby)
#   LABBY_INSTALL_CHANNEL stable|dev (default: stable; dev requires explicit opt-in)
#   LABBY_INSTALL_VERSION release tag, e.g. v0.22.2 (default: latest)
#   LABBY_ALLOW_SOURCE_FALLBACK allow cargo fallback after release failure (default: 0)
#   LABBY_INSTALL_RECOVER_ONLY settle a pending activation offline without installing (default: 0)
#   LABBY_INSTALL_ROLLBACK restore the previous verified binary offline (default: 0)
#   LABBY_INSTALL_LOCAL_BINARY install an exact local candidate (requires SHA-256)
#   LABBY_INSTALL_LOCAL_SHA256 expected digest for LABBY_INSTALL_LOCAL_BINARY
#   LABBY_INSTALL_DOWNLOAD_TO put the verified binary in this file and install nothing
#   LABBY_INSTALL_TARGET  with LABBY_INSTALL_DOWNLOAD_TO: another system's target
#                         triple, e.g. aarch64-apple-darwin (default: this one)
#   LABBY_INSTALL_NO_SETUP skip first-run setup after install (default: 0)
#   LABBY_SETUP_ROLE      noninteractive role: server|client
#   LABBY_SETUP_DEPLOYMENT server backend: native
#   LABBY_SETUP_HOST / LABBY_SETUP_PORT server listen address / port
#   LABBY_SETUP_SERVER_URL client server URL
#   LABBY_SETUP_PUBLIC_URL public browser/OAuth URL
#   LABBY_SETUP_AUTH      bearer|oauth|both
#   LABBY_SETUP_OAUTH     none|google|authelia
#   LABBY_SETUP_NO_BROWSER 1 avoid opening a browser
#
# Exit status: 0 done, 3 the binary to install does not run on this system,
# 4 there is no such release, or it has no build for this system.
# First-run setup returns its own status; any other failure is 1.

set -eu

REPO="${LABBY_INSTALL_REPO:-dinglebear-ai/labby}"
INSTALL_DIR="${LABBY_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${LABBY_INSTALL_VERSION:-latest}"
CHANNEL="${LABBY_INSTALL_CHANNEL:-stable}"
ALLOW_SOURCE_FALLBACK="${LABBY_ALLOW_SOURCE_FALLBACK:-0}"
ROLLBACK="${LABBY_INSTALL_ROLLBACK:-0}"
RECOVER_ONLY="${LABBY_INSTALL_RECOVER_ONLY:-0}"
EXPECTED_VERSION="${LABBY_INSTALL_EXPECTED_VERSION:-}"
EXPECTED_CHANNEL="${LABBY_INSTALL_EXPECTED_CHANNEL:-}"
LOCAL_BINARY="${LABBY_INSTALL_LOCAL_BINARY:-}"
LOCAL_SHA256="${LABBY_INSTALL_LOCAL_SHA256:-}"
DOWNLOAD_TO="${LABBY_INSTALL_DOWNLOAD_TO:-}"
TARGET="${LABBY_INSTALL_TARGET:-}"
NO_SETUP="${LABBY_INSTALL_NO_SETUP:-${LABBY_SKIP_SETUP:-0}}"
SETUP_ROLE="${LABBY_SETUP_ROLE:-}"
SETUP_DEPLOYMENT="${LABBY_SETUP_DEPLOYMENT:-}"
SETUP_HOST="${LABBY_SETUP_HOST:-}"
SETUP_PORT="${LABBY_SETUP_PORT:-}"
SETUP_SERVER_URL="${LABBY_SETUP_SERVER_URL:-}"
SETUP_PUBLIC_URL="${LABBY_SETUP_PUBLIC_URL:-}"
SETUP_AUTH="${LABBY_SETUP_AUTH:-}"
SETUP_OAUTH="${LABBY_SETUP_OAUTH:-}"
SETUP_DESKTOP="${LABBY_SETUP_DESKTOP:-}"
SETUP_NO_BROWSER="${LABBY_SETUP_NO_BROWSER:-0}"
INSTALL_METADATA_DIR="$INSTALL_DIR/.labby-install"
ARTIFACTS_DIR="$INSTALL_METADATA_DIR/artifacts"
TRANSACTION_LOCK="$INSTALL_METADATA_DIR/transaction-lock"
RECEIPT_PATH="$INSTALL_METADATA_DIR/receipt"
PREVIOUS_RECEIPT_PATH="$INSTALL_METADATA_DIR/previous-receipt"
ACTIVATION_JOURNAL="$INSTALL_METADATA_DIR/activation-journal"
CHANNEL_PATH="$INSTALL_DIR/.labby-update-channel"
TMP_ROOT=""
CREATED_TMP_DIR=""
UNCOMMITTED_ARTIFACT_DIR=""
TRANSACTION_LOCK_HELD=0
# The verifier comes from PATH or the pinned bootstrap below, never from an
# inherited variable of the same name.
unset GH_VERIFIER

cleanup() {
    # Another Ctrl-C must not cut the removal short.
    trap '' HUP INT PIPE TERM
    [ -z "$TMP_ROOT" ] || rm -rf "$TMP_ROOT" || :
    if [ "$TRANSACTION_LOCK_HELD" = 1 ]; then
        # Staging that never reached the prepared state changed nothing live.
        [ -e "$ACTIVATION_JOURNAL/state" ] || rm -rf "$ACTIVATION_JOURNAL" || :
        [ -z "$UNCOMMITTED_ARTIFACT_DIR" ] || rm -rf "$UNCOMMITTED_ARTIFACT_DIR" || :
    fi
    release_transaction_lock || :
}
# Some shells (dash) skip the EXIT trap when a signal ends them.
stop_on_signal() {
    trap - EXIT
    cleanup
    trap - "$1"
    kill -s "$1" "$$"
}

make_tmp_dir() {
    # Every directory lives under one root, so cleanup never splits a path.
    # Without a template, mktemp on macOS ignores TMPDIR.
    tmp_parent=${TMPDIR:-/tmp}
    [ -n "$TMP_ROOT" ] || TMP_ROOT=$(mktemp -d "${tmp_parent%/}/labby.XXXXXX") || fail "cannot create a private temporary directory"
    CREATED_TMP_DIR=$(mktemp -d "$TMP_ROOT/XXXXXX") || fail "cannot create a private temporary directory"
}

say() { printf '%s\n' "$*" >&2; }
fail() { say "install.sh: $*"; exit 1; }

require_command() {
    command -v "$1" >/dev/null 2>&1 || fail "$2"
}

# BEGIN GENERATED GITHUB VERIFIER BOOTSTRAP
# shellcheck shell=sh
# Generated trust code; edit this template and reviewed bootstrap-pins.json.
# Source this helper and call ensure_github_verifier <private temporary directory>.
github_verifier_version_ok() {
    "$1" --version 2>/dev/null | awk '
      NR == 1 && $1 == "gh" && $2 == "version" {
        split($3,v,".");
        if (v[1] ~ /^[0-9]+$/ && v[2] ~ /^[0-9]+$/ && v[3] ~ /^[0-9]+$/ &&
            (v[1] > 2 || (v[1] == 2 && (v[2] > 102 || (v[2] == 102 && v[3] >= 0))))) ok=1
      } END { exit !ok }'
}
ensure_github_verifier() {
    verifier_tmp=$(cd "$1" && pwd) || return 1
    GH_VERIFIER=${GH_VERIFIER:-$(command -v gh 2>/dev/null || true)}
    if [ -n "$GH_VERIFIER" ] && github_verifier_version_ok "$GH_VERIFIER" && "$GH_VERIFIER" attestation verify --help >/dev/null 2>&1; then
        case "$GH_VERIFIER" in /*) ;; *) GH_VERIFIER="$(cd "$(dirname "$GH_VERIFIER")" && pwd)/$(basename "$GH_VERIFIER")" ;; esac
        return 0
    fi
    verifier_platform="$(uname -s)/$(uname -m)"
    case "$verifier_platform" in
        Linux/x86_64) verifier_asset="gh_2.102.0_linux_amd64.tar.gz"; verifier_digest="bb766f710eef8ede859c18578c72c327597cd4c8a85b06001b1f3843c6019386"; verifier_member="gh_2.102.0_linux_amd64/bin/gh" ;;
        Linux/aarch64|Linux/arm64) verifier_asset="gh_2.102.0_linux_arm64.tar.gz"; verifier_digest="7862c86c72f43df3a2d93ddde6f473285b4e2af61b494849846827e513ef6484"; verifier_member="gh_2.102.0_linux_arm64/bin/gh" ;;
        Darwin/arm64) verifier_asset="gh_2.102.0_macOS_arm64.zip"; verifier_digest="da922c20d1792e5b2cbf375593d7a658acf034c12c84e007e71c76ef959c337e"; verifier_member="gh_2.102.0_macOS_arm64/bin/gh" ;;
        MINGW*/x86_64|MSYS*/x86_64|CYGWIN*/x86_64) verifier_asset="gh_2.102.0_windows_amd64.zip"; verifier_digest="ae64e556ecc240b200f7eba60d550e4bb60d78e860e69dd88c449405b86067f4"; verifier_member="bin/gh.exe" ;;
        MINGW*/aarch64|MINGW*/arm64|MSYS*/aarch64|MSYS*/arm64) verifier_asset="gh_2.102.0_windows_arm64.zip"; verifier_digest="5dcf12aa8525eabd0c46ec414f323ab6cf65229fc2cd46543cc705001bbaf223"; verifier_member="bin/gh.exe" ;;
        *) printf '%s\n' 'No pinned GitHub verifier is available for this platform.' >&2; return 1 ;;
    esac
    verifier_archive="$verifier_tmp/$verifier_asset"
    printf '%s\n' 'Bootstrapping pinned GitHub verifier 2.102.0 (no account required).' >&2
    curl --proto '=https' --proto-redir '=https' --tlsv1.2 --max-redirs 5 -fSL --connect-timeout 10 --max-time 120 --max-filesize 25000000 --retry 2 -o "$verifier_archive" "https://github.com/cli/cli/releases/download/v2.102.0/$verifier_asset" || return 1
    if command -v sha256sum >/dev/null 2>&1; then
        verifier_actual=$(sha256sum "$verifier_archive" | awk '{print $1}')
    elif command -v shasum >/dev/null 2>&1; then
        verifier_actual=$(shasum -a 256 "$verifier_archive" | awk '{print $1}')
    else
        printf '%s\n' 'A SHA-256 tool is required for the verifier bootstrap.' >&2; return 1
    fi
    [ "$verifier_actual" = "$verifier_digest" ] || { printf '%s\n' 'Pinned verifier checksum FAILED; downloaded code was not executed.' >&2; return 1; }
    case "$verifier_asset" in
        *.tar.gz) tar -xzf "$verifier_archive" -C "$verifier_tmp" "$verifier_member" || return 1 ;;
        *.zip) command -v unzip >/dev/null 2>&1 || { printf '%s\n' 'unzip is required for the macOS verifier bootstrap.' >&2; return 1; }; unzip -q "$verifier_archive" "$verifier_member" -d "$verifier_tmp" || return 1 ;;
    esac
    GH_VERIFIER="$verifier_tmp/$verifier_member"
    [ -f "$GH_VERIFIER" ] && [ ! -L "$GH_VERIFIER" ] || return 1
    chmod 700 "$GH_VERIFIER" || return 1
    if ! github_verifier_version_ok "$GH_VERIFIER" || ! "$GH_VERIFIER" attestation verify --help >/dev/null 2>&1; then
        printf '%s\n' 'Pinned verifier does not support the required policy.' >&2
        return 1
    fi
}
# END GENERATED GITHUB VERIFIER BOOTSTRAP

# Require the verifier before downloading release bytes. Published attestation
# bundles permit verification without a GitHub account; older releases use the
# authenticated attestation API. Both paths enforce the same signer policy.
require_release_prerequisites() {
    require_command curl "curl is required for release installation"
    require_command tar "tar is required to unpack the Labby release archive"
    if ! command -v sha256sum >/dev/null 2>&1 && ! command -v shasum >/dev/null 2>&1; then
        fail "sha256sum or shasum is required to verify the Labby release checksum"
    fi
    make_tmp_dir
    ensure_github_verifier "$CREATED_TMP_DIR" || fail "A verified GitHub CLI 2.102.0 or newer is required; verifier bootstrap failed"
}

print_banner() {
    say ""
    say "  _          _     _"
    say " | |    __ _| |__ | |__  _   _"
    say " | |   / _\` | '_ \\| '_ \\| | | |"
    say " | |__| (_| | |_) | |_) | |_| |"
    say " |_____\\__,_|_.__/|_.__/ \\__, |"
    say "                         |___/"
    say ""
    say "  One setup. Every interface."
    say ""
}

durability_barrier() { sync || fail "cannot durably flush installer transaction"; }

release_transaction_lock() {
    [ "$TRANSACTION_LOCK_HELD" != 0 ] || return 0
    # From here on the staging may be another installer's. Cleanup only finishes
    # an interrupted removal of our own lock.
    TRANSACTION_LOCK_HELD=released
    (
        # A signal must not leave a lock that has lost its owner.
        trap '' HUP INT PIPE TERM
        [ "$(cat "$TRANSACTION_LOCK/pid" 2>/dev/null || true)" != "$$" ] || rm -rf "$TRANSACTION_LOCK"
    )
}

process_started() {
    # Print when process $1 started, or nothing. The value stays the same while
    # the process lives, so it tells a later process with the same pid apart.
    if [ -r "/proc/$1/stat" ]; then
        sed 's/.*) //' "/proc/$1/stat" 2>/dev/null | awk '{ print $20 }'
    else
        TZ=UTC0 LC_ALL=C ps -o lstart= -p "$1" 2>/dev/null || :
    fi
}

lock_owner() {
    # Print the published pid, or nothing.
    published_owner=$(cat "$TRANSACTION_LOCK/pid" 2>/dev/null || true)
    case "$published_owner" in *[!0-9]*) ;; *) printf '%s' "$published_owner" ;; esac
}

lock_is_abandoned() {
    owner=$(lock_owner)
    # A lock without an owner is a starting installer until it is ten minutes old.
    [ -n "$owner" ] || { older_than_ten_minutes "$TRANSACTION_LOCK"; return; }
    # This installer has no lock yet, so its pid was used before.
    [ "$owner" != "$$" ] || return 0
    owner_started=$(process_started "$owner")
    # kill also fails for a live process of another user.
    kill -0 "$owner" 2>/dev/null || [ -n "$owner_started" ] || return 0
    # The file repeats the pid, so it never describes a newer lock's owner.
    recorded=$(cat "$TRANSACTION_LOCK/started" 2>/dev/null || true)
    case "$recorded" in
        "$owner "?*) [ -n "$owner_started" ] && [ "$recorded" != "$owner $owner_started" ] ;;
        *) return 1 ;;
    esac
}

older_than_ten_minutes() { [ -n "$(find "$1" -prune -mmin +10 2>/dev/null)" ]; }

replace_abandoned_lock() {
    # Only the holder of this guard removes a lock, and it checks the lock again
    # first. A lock that another installer just created is never removed.
    guard="$TRANSACTION_LOCK.takeover"
    ! older_than_ten_minutes "$guard" || rmdir "$guard" 2>/dev/null || :
    mkdir "$guard" 2>/dev/null || return 1
    if lock_is_abandoned; then
        stale="$TRANSACTION_LOCK.stale.$$"
        mv "$TRANSACTION_LOCK" "$stale" 2>/dev/null && rm -rf "$stale" || :
    fi
    replaced=0
    mkdir "$TRANSACTION_LOCK" 2>/dev/null || replaced=1
    rmdir "$guard"
    return "$replaced"
}

take_transaction_lock() (
    # A signal waits until the lock names its owner, so that cleanup can remove it.
    trap '' HUP INT PIPE TERM
    lock_hint="If no Labby installation is running, remove $TRANSACTION_LOCK and retry."
    if mkdir "$TRANSACTION_LOCK" 2>/dev/null; then
        :
    elif [ ! -d "$TRANSACTION_LOCK" ]; then
        mkdir "$TRANSACTION_LOCK" || fail "cannot create the installer lock at $TRANSACTION_LOCK"
    elif lock_is_abandoned; then
        replace_abandoned_lock || fail "another Labby installation is starting. $lock_hint"
    else
        owner=$(lock_owner)
        [ -n "$owner" ] || fail "another Labby installation is starting. $lock_hint"
        fail "another Labby installation is running (pid $owner). $lock_hint"
    fi
    if ! { printf '%s\n' "$$ $(process_started "$$")" >"$TRANSACTION_LOCK/started" &&
        printf '%s\n' "$$" >"$TRANSACTION_LOCK/pid"; }; then
        rm -rf "$TRANSACTION_LOCK"
        fail "cannot record the installer lock at $TRANSACTION_LOCK"
    fi
)

acquire_transaction_lock() {
    mkdir -p "$INSTALL_METADATA_DIR"
    TRANSACTION_LOCK_HELD=starting
    take_transaction_lock || { TRANSACTION_LOCK_HELD=0; exit 1; }
    TRANSACTION_LOCK_HELD=1
    durability_barrier
}

target_triple() {
    case "$TARGET" in
        '') ;;
        x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|aarch64-apple-darwin) echo "$TARGET"; return ;;
        *) fail "LABBY_INSTALL_TARGET has no build: $TARGET" ;;
    esac
    os="$(uname -s)"
    arch="$(uname -m)"
    case "$os" in
        Linux)
            case "$arch" in
                x86_64) echo "x86_64-unknown-linux-gnu" ;;
                aarch64|arm64) echo "aarch64-unknown-linux-gnu" ;;
                *) fail "unsupported platform ${os}/${arch}; supported: Linux/x86_64, Linux/arm64" ;;
            esac
            ;;
        Darwin)
            case "$arch" in
                arm64) echo "aarch64-apple-darwin" ;;
                *) fail "unsupported platform ${os}/${arch}; supported: macOS/arm64" ;;
            esac
            ;;
        *) fail "unsupported platform ${os}/${arch}; supported: Linux/x86_64, Linux/arm64 and macOS/arm64" ;;
    esac
}

sha256_check() {
    # $1 = file, $2 = expected-checksum file (file is "<hex>  <name>" format)
    expected="$(awk 'NR == 1 { print $1 }' "$2")"
    [ "${#expected}" -eq 64 ] || return 1
    case "$expected" in *[!0-9A-Fa-f]*) return 1 ;; esac
    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$1" | awk '{print $1}')"
        [ "$expected" = "$actual" ]
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "$1" | awk '{print $1}')"
        [ "$expected" = "$actual" ]
    else
        fail "no sha256sum/shasum found and checksum verification is required"
    fi
}

verify_release_provenance() {
    artifact=$1
    resolved=$2
    bundle=${3:-}
    [ -n "${GH_VERIFIER:-}" ] || fail "GitHub verifier was not prepared"
    # Pin the trust root: GH_HOST or a gh config default must not redirect
    # attestation verification to another host.
    set -- "$artifact"
    if [ -n "$bundle" ]; then
        set -- "$@" --bundle "$bundle"
    fi
    if [ -n "$bundle" ]; then
        make_tmp_dir
        GH_TOKEN='' GITHUB_TOKEN='' GH_ENTERPRISE_TOKEN='' GITHUB_ENTERPRISE_TOKEN='' GH_HOST=github.com GH_CONFIG_DIR="$CREATED_TMP_DIR" \
            "$GH_VERIFIER" attestation verify "$@" \
        --hostname github.com \
        --repo "$REPO" \
        --signer-workflow "$REPO/.github/workflows/release.yml" \
        --source-ref "refs/tags/$resolved" \
        --deny-self-hosted-runners >/dev/null \
        || fail "GitHub provenance verification FAILED for $asset"
    else
        "$GH_VERIFIER" attestation verify "$@" --hostname github.com --repo "$REPO" --signer-workflow "$REPO/.github/workflows/release.yml" --source-ref "refs/tags/$resolved" --deny-self-hosted-runners >/dev/null || fail "GitHub provenance verification FAILED for $asset"
    fi
    say "GitHub provenance verified"
}

validate_release_channel() {
    case "$CHANNEL" in stable|dev) ;; *) fail "LABBY_INSTALL_CHANNEL must be stable or dev" ;; esac
    [ "$VERSION" != latest ] || return 0
    # grep anchors match individual lines; reject receipt/control separators first.
    case "$VERSION" in *[!0-9vde.-]*) fail "invalid immutable release tag" ;; esac
    case "$CHANNEL" in
        stable) pattern='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' ;;
        dev) pattern='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-dev\.[1-9][0-9]*$' ;;
    esac
    printf '%s\n' "$VERSION" | LC_ALL=C grep -Eq "$pattern" ||
        fail "release tag $VERSION does not match LABBY_INSTALL_CHANNEL=$CHANNEL"
}

ensure_discovery_parser() {
    # Use the host's jq when available; minimal systems get a private,
    # checksum-pinned jq binary (never install it globally). Pins were checked
    # against the jqlang/jq jq-1.8.2 release API and published sha256sum.txt.
    DISCOVERY_JQ=$(command -v jq 2>/dev/null || true)
    [ -z "$DISCOVERY_JQ" ] || return 0
    case "$(uname -s)/$(uname -m)" in
        Linux/x86_64) jq_asset=jq-linux-amd64; jq_digest=b1c22172dd303f3be49e935aa56aa48a8b7a46e0bc838b4997d3bb451495870f ;;
        Linux/aarch64|Linux/arm64) jq_asset=jq-linux-arm64; jq_digest=8b85c817833814ddca00a144c33705546355afccf0cf39b188f3cdb48b852309 ;;
        Darwin/arm64) jq_asset=jq-macos-arm64; jq_digest=2d75340ba57a4b4b4c8708a21c2dc8e958a48aaa8bba13b27f77f6e4c0eca07e ;;
        *) say "No pinned release catalog parser is available for this platform"; return 1 ;;
    esac
    DISCOVERY_JQ="$discovery_dir/jq"
    say "Bootstrapping pinned jq 1.8.2 for anonymous release discovery."
    curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 --max-redirs 5 -fsSL --connect-timeout 10 --max-time 60 --max-filesize 3000000 -o "$DISCOVERY_JQ" "https://github.com/jqlang/jq/releases/download/jq-1.8.2/$jq_asset" || return 1
    [ -f "$DISCOVERY_JQ" ] && [ ! -L "$DISCOVERY_JQ" ] || return 1
    printf '%s\n' "$jq_digest" >"$discovery_dir/jq.sha256" || return 1
    sha256_check "$DISCOVERY_JQ" "$discovery_dir/jq.sha256" || { say "Pinned jq checksum FAILED; downloaded code was not executed."; return 1; }
    chmod 700 "$DISCOVERY_JQ" || return 1
}

fetch_release_page() (
    # Keep an owned watchdog and cancellation cleanup even though curl has
    # native deadlines. No GitHub CLI credentials or curl config are consulted.
    release_api_pid=
    release_timer_pid=
    stop_release_request() {
        [ -z "$release_api_pid" ] || kill -KILL "$release_api_pid" 2>/dev/null || true
        [ -z "$release_timer_pid" ] || kill "$release_timer_pid" 2>/dev/null || true
        [ -z "$release_api_pid" ] || wait "$release_api_pid" 2>/dev/null || true
        [ -z "$release_timer_pid" ] || wait "$release_timer_pid" 2>/dev/null || true
    }
    trap stop_release_request 0
    trap 'exit 1' 1 2 15
    curl -q --globoff --proto '=https' --tlsv1.2 --connect-timeout 10 --max-time 30 --max-filesize 4194304 \
        -fsS --header 'Accept: application/vnd.github+json' --user-agent 'labby-installer' \
        -o "$discovery_dir/catalog.json" -w '%{http_code}' \
        "https://api.github.com/repos/$REPO/releases?per_page=100&page=$discovery_page" >"$discovery_dir/status" &
    release_api_pid=$!
    (
        release_seconds=0
        while [ "$release_seconds" -lt 30 ]; do
            sleep 1
            kill -0 "$release_api_pid" 2>/dev/null || exit 0
            release_seconds=$((release_seconds + 1))
        done
        # Enforce the deadline even if a stuck request ignores SIGTERM.
        kill -KILL "$release_api_pid" 2>/dev/null || true
    ) &
    release_timer_pid=$!
    release_result=0
    wait "$release_api_pid" || release_result=$?
    release_api_pid=
    [ "$release_result" -eq 0 ] || exit "$release_result"
    [ "$(cat "$discovery_dir/status")" = 200 ] || exit 1
    [ "$(wc -c <"$discovery_dir/catalog.json")" -le 4194304 ] || exit 1
    "$DISCOVERY_JQ" -ers "$discovery_query" "$discovery_dir/catalog.json"
)

latest_release_with_asset() {
    # Search at most 500 releases; incomplete/failed pages never permit fallback.
    discovery_asset=$1
    discovery_dir=$2
    ensure_discovery_parser || return 1
    : >"$discovery_dir/tags"
    if [ "$CHANNEL" = dev ]; then discovery_prerelease=true; else discovery_prerelease=false; fi
    discovery_query='if length != 1 or (.[0] | type != "array") then error("invalid release page") else .[0] | length, (.[] | select(type == "object") | select(.draft == false and .prerelease == '"$discovery_prerelease"') | select(.tag_name | type == "string") | select(.assets | type == "array") | select(any(.assets[]; type == "object" and .name == "'"$discovery_asset"'")) | [.tag_name] | @tsv) end'
    discovery_page=1
    while [ "$discovery_page" -le 5 ]; do
        fetch_release_page >"$discovery_dir/page" || return 1
        discovery_count=$(sed -n '1p' "$discovery_dir/page")
        case "$discovery_count" in ''|*[!0-9]*) return 1 ;; esac
        sed '1d' "$discovery_dir/page" >>"$discovery_dir/tags" || return 1
        [ "$discovery_count" -ge 100 ] || break
        [ "$discovery_page" -lt 5 ] || return 1
        discovery_page=$((discovery_page + 1))
    done
    # Compare decimal components as strings, avoiding awk floating-point loss
    # and platform-specific sort -V. Only canonical channel tags are candidates.
    LC_ALL=C awk -v channel="$CHANNEL" '
      function greater(a,b, aa,bb,n,i) {
        gsub(/^v/, "", a); gsub(/-dev\./, ".", a)
        gsub(/^v/, "", b); gsub(/-dev\./, ".", b)
        n=split(a,aa,"."); split(b,bb,".")
        for(i=1;i<=n;i++) {
          if(length(aa[i]) != length(bb[i])) return length(aa[i]) > length(bb[i])
          if("x" aa[i] != "x" bb[i]) return "x" aa[i] > "x" bb[i]
        }
        return 0
      }
      {
        valid = channel == "dev" ? /^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-dev\.[1-9][0-9]*$/ : /^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/
        if(valid && (best == "" || greater($0,best))) best=$0
      }
      END { if(best != "") print best }
    ' "$discovery_dir/tags"
}

binary_sha256() (
    if command -v sha256sum >/dev/null 2>&1; then
        checksum_output=$(sha256sum "$1") || exit 1
    elif command -v shasum >/dev/null 2>&1; then
        checksum_output=$(shasum -a 256 "$1") || exit 1
    else
        fail "no sha256sum/shasum found; artifact identity cannot be recorded"
    fi
    printf '%s\n' "$checksum_output" | awk '{print $1}'
)

receipt_value() {
    # Receipt values are deliberately a restricted, non-executable format.
    case "$1" in
        *[!A-Za-z0-9._+:/@-]*) fail "unsafe receipt value: $1" ;;
        *) printf '%s' "$1" ;;
    esac
}

write_receipt() {
    # $1 = destination, $2 = source, $3 = requested version,
    # $4 = resolved version, $5 = binary digest.
    # The destination is inside the activation journal, which is not live until
    # it is prepared, so a partial receipt never outlives a failed write.
    destination=$1
    receipt_source=$(receipt_value "$2") || return 1
    receipt_requested=$(receipt_value "$3") || return 1
    receipt_resolved=$(receipt_value "$4") || return 1
    receipt_digest=$(receipt_value "$5") || return 1
    receipt_installed_at=$(date -u '+%Y-%m-%dT%H:%M:%SZ') || return 1
    printf 'format=1\nsource=%s\nrequested_version=%s\nresolved_version=%s\nsha256=%s\nartifact_sha256=%s\ninstalled_at=%s\n' \
        "$receipt_source" "$receipt_requested" "$receipt_resolved" "$receipt_digest" \
        "$artifact_identity" "$receipt_installed_at" >"$destination" || return 1
    chmod 600 "$destination"
}

receipt_field() {
    key=$1
    receipt=$2
    sed -n "s/^${key}=//p" "$receipt" | head -n 1
}

restore_backup() {
    # $1 = backup, $2 = live file, $3 = mode.
    # Prepare the file beside the backup, so a failure never leaves a partial
    # live file. A link needs no free space. The backup itself stays until every
    # file is restored.
    # An interrupted recovery may already have linked it into place.
    # shellcheck disable=SC3013 # Without -ef support, the steps below still run.
    if [ "$1" -ef "$2" ] 2>/dev/null; then return 0; fi
    restored="$ACTIVATION_JOURNAL/restore"
    rm -f "$restored"
    if { { chmod "$3" "$1" && ln "$1" "$restored"; } 2>/dev/null || install -m "$3" "$1" "$restored"; } &&
        mv -f "$restored" "$2"; then
        return 0
    fi
    rm -f "$restored"
    return 1
}

recover_activation() {
    [ -d "$ACTIVATION_JOURNAL" ] || return 0
    if [ ! -f "$ACTIVATION_JOURNAL/state" ]; then
        rm -rf "$ACTIVATION_JOURNAL" || {
            say "activation recovery FAILED removing unprepared journal"
            return 1
        }
        return 0
    fi
    say "recovering interrupted installation transaction"
    recovery_failed=0
    for recovery_name in binary receipt previous channel; do
        [ "$recovery_name" != channel ] || [ -f "$ACTIVATION_JOURNAL/channel-managed" ] || continue
        case "$recovery_name" in
            channel) recovery_target="$CHANNEL_PATH"; recovery_mode=600 ;;
            binary) recovery_target="$INSTALL_DIR/labby"; recovery_mode=755 ;;
            receipt) recovery_target="$RECEIPT_PATH"; recovery_mode=600 ;;
            previous) recovery_target="$PREVIOUS_RECEIPT_PATH"; recovery_mode=600 ;;
        esac
        if [ -f "$ACTIVATION_JOURNAL/old-${recovery_name}.present" ]; then
            if [ ! -f "$ACTIVATION_JOURNAL/old-${recovery_name}" ] ||
                ! restore_backup "$ACTIVATION_JOURNAL/old-${recovery_name}" "$recovery_target" "$recovery_mode"; then
                say "activation recovery FAILED restoring $recovery_name"
                recovery_failed=1
            fi
        elif ! rm -f "$recovery_target"; then
            say "activation recovery FAILED removing new $recovery_name"
            recovery_failed=1
        fi
    done
    [ "$recovery_failed" -eq 0 ] || return 1
    # Retire the restore marker before deleting backups. Cancellation during
    # cleanup must not make a later recovery interpret missing backups as files
    # that were absent from the committed installation.
    rm -f "$ACTIVATION_JOURNAL/state" || {
        say "activation recovery FAILED retiring completed journal"
        return 1
    }
    rm -rf "$ACTIVATION_JOURNAL" || {
        say "activation recovery FAILED removing completed journal"
        return 1
    }
    durability_barrier
    say "interrupted installation transaction restored"
}

write_activation_state() {
    state_tmp="$ACTIVATION_JOURNAL/.state.$$"
    printf '%s\n' "$1" >"$state_tmp" || return 1
    chmod 600 "$state_tmp" || return 1
    mv -f "$state_tmp" "$ACTIVATION_JOURNAL/state" || return 1
    durability_barrier
}

receipt_digest() {
    [ -f "$1" ] || return 0
    identity=$(receipt_field artifact_sha256 "$1")
    [ -n "$identity" ] || identity=$(receipt_field sha256 "$1")
    printf '%s\n' "$identity"
}

prune_unreferenced_artifacts() {
    current=$(receipt_digest "$RECEIPT_PATH")
    previous=$(receipt_digest "$PREVIOUS_RECEIPT_PATH")
    [ -d "$ARTIFACTS_DIR" ] || return 0
    # Without a readable current identity nothing can be called unreferenced.
    [ -n "$current" ] && [ -f "$ARTIFACTS_DIR/$current/labby" ] || return 0
    for directory in "$ARTIFACTS_DIR"/*; do
        [ -d "$directory" ] || continue
        digest=${directory##*/}
        [ "$digest" = "$current" ] || [ "$digest" = "$previous" ] || rm -rf "$directory"
    done
    durability_barrier
}

# Releases through 2.11 unpacked a tailcat/ directory beside the binary. Nothing
# reads it now. Its manifest marks it as ours; leave anything else alone.
remove_retired_companions() {
    retired_companions="$INSTALL_DIR/tailcat"
    [ -d "$retired_companions" ] && [ ! -L "$retired_companions" ] && [ -f "$retired_companions/manifest.json" ] || return 0
    rm -rf "$retired_companions" || say "could not remove unused files at $retired_companions"
}

require_runnable_binary() {
    # $1 = staged binary, $2 = release tag it must report, or empty.
    # Run from the install directory: a temporary directory may forbid execution.
    if ! reported_version=$("$1" --version </dev/null); then
        say "install.sh: labby ${resolved_version} does not run on this system; the installed version was not changed.
Prebuilt Linux binaries need glibc 2.39 or newer. On an older system, build Labby from source."
        # A source build may still run here.
        [ "$install_source:$ALLOW_SOURCE_FALLBACK" != release:1 ] || return 1
        exit 3
    fi
    [ -z "$2" ] || [ "${reported_version##* }" = "${2#v}" ] ||
        fail "release $2 contains a binary that reports '$reported_version'; the installed version was not changed"
}

back_up_live_file() {
    # $1 = live file, $2 = name in the activation journal.
    [ -f "$1" ] || return 0
    cp "$1" "$activation_dir/old-$2" || return 1
    # Not ":": a failed redirection of a special builtin ends the whole shell.
    true >"$activation_dir/old-$2.present"
}

# Every step checks its own status: callers may run this as a condition, where
# the shell ignores set -e. Nothing live changes before the prepared state.
install_binary_atomic() {
    # $1 = source binary, $2 = provenance, $3 = resolved version, $4 = artifact
    # identity (default: binary digest), $5 = tag the binary must report.
    source_binary=$1
    install_source=$2
    resolved_version=$3
    expected_release=${5:-}
    mkdir -p "$INSTALL_DIR" "$ARTIFACTS_DIR" || fail "cannot create $ARTIFACTS_DIR"
    chmod 700 "$INSTALL_METADATA_DIR" "$ARTIFACTS_DIR" || fail "cannot protect $INSTALL_METADATA_DIR"
    recover_activation || fail "activation recovery FAILED; journal retained at $ACTIVATION_JOURNAL"
    # mv would put the new binary inside a directory of that name.
    [ ! -d "$INSTALL_DIR/labby" ] || fail "$INSTALL_DIR/labby is a directory; move it or set LABBY_INSTALL_DIR"
    digest=$(binary_sha256 "$source_binary") || fail "cannot read the new binary at $source_binary"
    artifact_identity=${4:-$digest}
    [ "${#artifact_identity}" -eq 64 ] || fail "invalid artifact identity"
    case "$artifact_identity" in *[!0-9a-f]*) fail "invalid artifact identity" ;; esac
    artifact_dir="$ARTIFACTS_DIR/$artifact_identity"
    artifact="$artifact_dir/labby"
    if [ ! -f "$artifact" ]; then
        UNCOMMITTED_ARTIFACT_DIR=$artifact_dir
        mkdir -p "$artifact_dir" || fail "cannot create $artifact_dir"
        chmod 700 "$artifact_dir" || fail "cannot protect $artifact_dir"
        artifact_tmp=$(mktemp "$artifact_dir/.labby.XXXXXX") || fail "cannot stage the new binary in $artifact_dir"
        install -m 755 "$source_binary" "$artifact_tmp" || fail "cannot store the new binary in $artifact_dir"
        mv -f "$artifact_tmp" "$artifact" || fail "cannot store the new binary in $artifact_dir"
        durability_barrier
    elif [ "$(binary_sha256 "$artifact")" != "$digest" ]; then
        fail "cached artifact digest does not match its content: $digest"
    fi
    activation_dir="$ACTIVATION_JOURNAL"
    mkdir "$activation_dir" || fail "cannot create $activation_dir"
    chmod 700 "$activation_dir" || fail "cannot protect $activation_dir"
    install -m 755 "$artifact" "$activation_dir/new-binary" || fail "cannot stage the new binary in $activation_dir"
    require_runnable_binary "$activation_dir/new-binary" "$expected_release" || {
        [ -z "$UNCOMMITTED_ARTIFACT_DIR" ] || rm -rf "$UNCOMMITTED_ARTIFACT_DIR"
        return 1
    }
    write_receipt "$activation_dir/receipt" "$install_source" "$VERSION" "$resolved_version" "$digest" ||
        fail "cannot write the installation receipt"
    # The older rollback version stays when the active binary is reinstalled, or
    # when the current receipt names no stored artifact that could be restored.
    if [ -f "$RECEIPT_PATH" ] && [ "$(receipt_field sha256 "$RECEIPT_PATH")" != "$digest" ] &&
        [ -f "$ARTIFACTS_DIR/$(receipt_digest "$RECEIPT_PATH")/labby" ]; then
        cp "$RECEIPT_PATH" "$activation_dir/new-previous" && chmod 600 "$activation_dir/new-previous" ||
            fail "cannot stage the previous installation receipt"
    fi
    back_up_live_file "$INSTALL_DIR/labby" binary || fail "cannot back up the installed binary"
    back_up_live_file "$RECEIPT_PATH" receipt || fail "cannot back up the installation receipt"
    back_up_live_file "$PREVIOUS_RECEIPT_PATH" previous || fail "cannot back up the previous installation receipt"
    true >"$activation_dir/channel-managed" || fail "cannot stage the update channel marker"
    if [ -e "$CHANNEL_PATH" ] || [ -L "$CHANNEL_PATH" ]; then
        [ -f "$CHANNEL_PATH" ] && [ ! -L "$CHANNEL_PATH" ] || fail "update channel marker must be a regular file"
        back_up_live_file "$CHANNEL_PATH" channel || fail "cannot back up the update channel marker"
    fi
    printf '%s\n' "$CHANNEL" >"$activation_dir/new-channel" && chmod 600 "$activation_dir/new-channel" ||
        fail "cannot stage the update channel marker"
    write_activation_state prepared || fail "cannot record the prepared installation"
    UNCOMMITTED_ARTIFACT_DIR=""

    if ! (
        mv -f "$activation_dir/new-binary" "$INSTALL_DIR/labby" &&
        write_activation_state binary-activated &&
        { [ ! -f "$activation_dir/new-previous" ] || mv -f "$activation_dir/new-previous" "$PREVIOUS_RECEIPT_PATH"; } &&
        write_activation_state previous-receipt-activated &&
        mv -f "$activation_dir/new-channel" "$CHANNEL_PATH" &&
        write_activation_state channel-activated &&
        mv -f "$activation_dir/receipt" "$RECEIPT_PATH" &&
        write_activation_state receipt-activated
    ); then
        say "activation failed; restoring the complete prior installation transaction"
        recover_activation || fail "activation recovery FAILED; journal retained at $ACTIVATION_JOURNAL"
        return 1
    fi
    rm -f "$ACTIVATION_JOURNAL/state" || fail "cannot retire activation journal; backups retained at $ACTIVATION_JOURNAL"
    durability_barrier
    rm -rf "$ACTIVATION_JOURNAL"
    durability_barrier
    prune_unreferenced_artifacts
    remove_retired_companions
}

install_local_binary() {
    [ -f "$LOCAL_BINARY" ] || fail "LABBY_INSTALL_LOCAL_BINARY is not a regular file"
    [ "${#LOCAL_SHA256}" -eq 64 ] || fail "LABBY_INSTALL_LOCAL_SHA256 must be a 64-character SHA-256 digest"
    case "$LOCAL_SHA256" in *[!0-9a-f]*) fail "LABBY_INSTALL_LOCAL_SHA256 must be lowercase hexadecimal" ;; esac
    make_tmp_dir
    local_staged="$CREATED_TMP_DIR/labby"
    install -m 755 "$LOCAL_BINARY" "$local_staged"
    local_actual=$(binary_sha256 "$local_staged")
    [ "$local_actual" = "$LOCAL_SHA256" ] || fail "local candidate checksum verification FAILED"
    install_binary_atomic "$local_staged" local "$VERSION"
}

rollback_offline() {
    [ -f "$PREVIOUS_RECEIPT_PATH" ] || fail "no previous verified installation is available for offline rollback"
    prior_digest=$(receipt_field sha256 "$PREVIOUS_RECEIPT_PATH")
    prior_source=$(receipt_field source "$PREVIOUS_RECEIPT_PATH")
    prior_requested=$(receipt_field requested_version "$PREVIOUS_RECEIPT_PATH")
    prior_resolved=$(receipt_field resolved_version "$PREVIOUS_RECEIPT_PATH")
    [ "${#prior_digest}" -eq 64 ] || fail "previous install receipt has an invalid artifact digest"
    case "$prior_digest" in *[!0-9a-f]*) fail "previous install receipt has an invalid artifact digest" ;; esac
    prior_identity=$(receipt_digest "$PREVIOUS_RECEIPT_PATH")
    [ "${#prior_identity}" -eq 64 ] || fail "invalid previous artifact identity"
    case "$prior_identity" in *[!0-9a-f]*) fail "invalid previous artifact identity" ;; esac
    # A changed binary or receipt is still repaired from the stored artifact.
    if [ -f "$RECEIPT_PATH" ] && [ "$(receipt_field sha256 "$RECEIPT_PATH")" = "$prior_digest" ] &&
        [ -f "$INSTALL_DIR/labby" ] && [ "$(binary_sha256 "$INSTALL_DIR/labby")" = "$prior_digest" ]; then
        fail "the only version kept for rollback, ${prior_resolved}, is already installed; set LABBY_INSTALL_VERSION to install another release"
    fi
    prior_artifact="$ARTIFACTS_DIR/$prior_identity/labby"
    [ -f "$prior_artifact" ] || fail "previous verified artifact is unavailable: $prior_digest"
    actual_digest=$(binary_sha256 "$prior_artifact")
    [ "$actual_digest" = "$prior_digest" ] || fail "previous artifact digest does not match its receipt"

    VERSION=$prior_requested
    case "$prior_resolved" in *-dev.*) CHANNEL=dev ;; *) CHANNEL=stable ;; esac
    install_binary_atomic "$prior_artifact" "$prior_source" "$prior_resolved" "$prior_identity"
    # An older binary with Tailcat enabled will not start without the files cached with it.
    prior_companions="$ARTIFACTS_DIR/$prior_identity/tailcat"
    if [ -d "$prior_companions" ] && [ ! -e "$INSTALL_DIR/tailcat" ]; then
        cp -Rp "$prior_companions" "$INSTALL_DIR/tailcat" || {
            rm -rf "$INSTALL_DIR/tailcat"
            fail "cannot restore the companion files of ${prior_resolved}"
        }
    fi
    say "restored verified installation ${prior_resolved} (${prior_digest}) without network access"
}

is_missing() {
    # Whether GitHub says that $1 is not there. Only a definitive 404 does: any
    # other failure says nothing about it.
    missing_http=$(curl --head --proto '=https' --proto-redir '=https' --tlsv1.2 --max-redirs 5 -fsSL --connect-timeout 10 --max-time 60 --retry 3 -w '%{http_code}' -o /dev/null "$1") || :
    [ "$missing_http" = 404 ]
}

release_is_missing() {
    # $1 = the archive. A release that lacks only its checksum is not missing.
    is_missing "$1.sha256" && is_missing "$1" || return 1
    say "install.sh: there is no release ${resolved_version} with a build for ${TARGET:-$(uname -s)/$(uname -m)}; the installed version was not changed."
    # Its tag may still be there to build from.
    [ "$ALLOW_SOURCE_FALLBACK" = 1 ] || exit 4
}

install_from_release() {
    require_release_prerequisites
    triple="$(target_triple)" || return 1
    asset="lab-${triple}.tar.gz"
    if [ "$VERSION" = "latest" ]; then
        make_tmp_dir
        resolved_version="$(latest_release_with_asset "$asset" "$CREATED_TMP_DIR" || true)"
        if [ -n "$resolved_version" ]; then
            say "resolved latest binary release to ${resolved_version}"
            base="https://github.com/${REPO}/releases/download/${resolved_version}"
        else
            say "could not resolve a concrete latest release containing $asset"
            return 1
        fi
    else
        resolved_version=$VERSION
        base="https://github.com/${REPO}/releases/download/${VERSION}"
    fi

    make_tmp_dir
    tmp="$CREATED_TMP_DIR"

    # A bundle is untrusted input until gh validates its signature, artifact
    # digest, repository, workflow and source ref. Never fall back after a
    # published bundle fails verification.
    provenance_bundle=
    bundle_status=0
    bundle_http=$(curl --proto '=https' --proto-redir '=https' --tlsv1.2 --max-redirs 5 -fsSL --connect-timeout 10 --max-time 60 --retry 3 --max-filesize 5000000 -w '%{http_code}' -o "$tmp/$asset.sigstore.jsonl" "${base}/${asset}.sigstore.jsonl") || bundle_status=$?
    case "$bundle_status:$bundle_http" in
        0:200)
            [ -s "$tmp/$asset.sigstore.jsonl" ] || fail "empty release provenance bundle for $asset"
            provenance_bundle="$tmp/$asset.sigstore.jsonl"
            ;;
        # macOS curl can report HTTP errors as CURLE_RECV_ERROR (56).
        # Only a definitive 404 permits authenticated legacy verification.
        22:404|56:404)
            "$GH_VERIFIER" auth status --hostname github.com >/dev/null 2>&1 || {
                ! release_is_missing "${base}/${asset}" || return 1
                fail "This older release has no public provenance bundle; GitHub CLI must be authenticated to fetch Labby release attestations"
            }
            ;;
        *) fail "release provenance bundle could not be retrieved; refusing authenticated fallback" ;;
    esac

    say "downloading ${base}/${asset} ..."
    curl --proto '=https' --proto-redir '=https' --tlsv1.2 --max-redirs 5 -fsSL --connect-timeout 10 --max-time 300 --retry 3 -o "$tmp/$asset" "${base}/${asset}" || {
        release_is_missing "${base}/${asset}" || :
        return 1
    }
    if curl --proto '=https' --proto-redir '=https' --tlsv1.2 --max-redirs 5 -fsSL --connect-timeout 10 --max-time 300 --retry 3 -o "$tmp/$asset.sha256" "${base}/${asset}.sha256"; then
        sha256_check "$tmp/$asset" "$tmp/$asset.sha256" \
            || fail "checksum verification FAILED for $asset — aborting"
        say "sha256 verified"
    else
        fail "no .sha256 asset published for $asset; release installs require checksum verification"
    fi

    verify_release_provenance "$tmp/$asset" "$resolved_version" "$provenance_bundle"

    tar -xzf "$tmp/$asset" -C "$tmp" || fail "cannot unpack $asset"
    bin="$tmp/labby"
    [ -f "$bin" ] && [ ! -L "$bin" ] || fail "archive $asset did not contain a 'labby' binary"

    if [ -n "$DOWNLOAD_TO" ]; then
        mv "$bin" "$DOWNLOAD_TO" || fail "cannot write $DOWNLOAD_TO"
        return 0
    fi
    archive_digest=$(binary_sha256 "$tmp/$asset") || fail "cannot read $asset"
    install_binary_atomic "$bin" release "$resolved_version" "$archive_digest" "$resolved_version"
}

run_first_run_setup() {
    [ "$NO_SETUP" = "1" ] && {
        say "setup skipped (LABBY_INSTALL_NO_SETUP=1)"
        return 0
    }

    setup_binary="$INSTALL_DIR/labby"
    [ -x "$setup_binary" ] || fail "installed binary is not executable: $setup_binary"
    say ""
    say "[2/2] Configure Labby"

    if [ -n "$SETUP_ROLE" ]; then
        set -- setup --role "$SETUP_ROLE" --yes
        if [ "$SETUP_ROLE" = "server" ]; then
            set -- "$@" --deployment "${SETUP_DEPLOYMENT:-native}"
        elif [ -n "$SETUP_DEPLOYMENT" ]; then
            set -- "$@" --deployment "$SETUP_DEPLOYMENT"
        fi
        [ -z "$SETUP_HOST" ] || set -- "$@" --host "$SETUP_HOST"
        [ -z "$SETUP_PORT" ] || set -- "$@" --port "$SETUP_PORT"
        [ -z "$SETUP_SERVER_URL" ] || set -- "$@" --server-url "$SETUP_SERVER_URL"
        [ -z "$SETUP_PUBLIC_URL" ] || set -- "$@" --public-url "$SETUP_PUBLIC_URL"
        [ -z "$SETUP_AUTH" ] || set -- "$@" --auth "$SETUP_AUTH"
        [ -z "$SETUP_OAUTH" ] || set -- "$@" --oauth "$SETUP_OAUTH"
        case "$SETUP_DESKTOP" in
            ''|0|false|no) ;;
            *) printf '%s\n' 'Ignoring LABBY_SETUP_DESKTOP: Labby no longer ships a desktop app.' >&2 ;;
        esac
        [ "$SETUP_NO_BROWSER" != "1" ] || set -- "$@" --no-browser
        "$setup_binary" "$@"
        return
    fi

    if [ -t 0 ]; then
        "$setup_binary" setup
    elif tty </dev/tty >/dev/null 2>&1; then
        "$setup_binary" setup </dev/tty
    else
        fail "setup needs an interactive terminal or LABBY_SETUP_ROLE. Set LABBY_INSTALL_NO_SETUP=1 only when you intentionally want a binary-only install."
    fi
}

install_from_source() {
    [ "$CHANNEL" != dev ] || [ "$VERSION" != latest ] || fail "dev source fallback requires an explicit immutable dev tag"
    command -v cargo >/dev/null 2>&1 || return 1
    say "release install failed — building from source (this takes a while) ..."
    make_tmp_dir
    cargo_root="$CREATED_TMP_DIR"
    if [ "$VERSION" = "latest" ]; then
        command -v git >/dev/null 2>&1 || fail "git is required to resolve an immutable source revision"
        source_revision=$(git ls-remote "https://github.com/${REPO}" HEAD | awk 'NR == 1 { print $1 }')
        case "$source_revision" in
            '') fail "could not resolve the source repository HEAD" ;;
            *[!0-9a-f]*) fail "source repository returned an invalid revision" ;;
        esac
        [ "${#source_revision}" -eq 40 ] || [ "${#source_revision}" -eq 64 ] \
            || fail "source repository returned an invalid revision"
        cargo install --git "https://github.com/${REPO}" --rev "$source_revision" labby --bin labby --all-features --root "$cargo_root" ||
            fail "source build failed"
        source_identity="rev:${source_revision}"
    else
        cargo install --git "https://github.com/${REPO}" --tag "$VERSION" labby --bin labby --all-features --root "$cargo_root" ||
            fail "source build failed"
        source_identity="$VERSION"
    fi
    install_binary_atomic "$cargo_root/bin/labby" source "$source_identity" ||
        fail "could not activate the source build"
}

check_expected_installation() {
    [ "${LABBY_INSTALL_EXPECTED_VERSION+x}${LABBY_INSTALL_EXPECTED_CHANNEL+x}" != "" ] || return 0
    [ -n "$EXPECTED_VERSION" ] && [ -n "$EXPECTED_CHANNEL" ] || fail "expected installation guard requires version and channel"
    case "$EXPECTED_CHANNEL" in stable|dev) ;; *) fail "expected installation channel must be stable or dev" ;; esac
    [ -f "$INSTALL_DIR/labby" ] || fail "installed binary changed before update; retry from current installation"
    actual_version=$("$INSTALL_DIR/labby" --version) || fail "cannot read installed version before update"
    actual_version=$(printf '%s' "$actual_version" | awk '{ lines = lines $0 "\n" } END { sub(/^[[:space:]]+/, "", lines); sub(/[[:space:]]+$/, "", lines); printf "%s", lines }')
    actual_channel=stable
    if [ -e "$CHANNEL_PATH" ] || [ -L "$CHANNEL_PATH" ]; then
        [ -f "$CHANNEL_PATH" ] && [ ! -L "$CHANNEL_PATH" ] || fail "update channel marker must be a regular file"
        actual_channel=$(cat "$CHANNEL_PATH") || fail "cannot read update channel marker"
        actual_channel=$(printf '%s' "$actual_channel" | awk '{ lines = lines $0 "\n" } END { sub(/^[[:space:]]+/, "", lines); sub(/[[:space:]]+$/, "", lines); printf "%s", lines }')
        case "$actual_channel" in stable|dev) ;; *) fail "invalid update channel marker" ;; esac
    fi
    [ "$actual_version" = "$EXPECTED_VERSION" ] && [ "$actual_channel" = "$EXPECTED_CHANNEL" ] ||
        fail "installed version or channel changed before update; retry from current installation"
}

note_labby_on_path() {
    found_labby=$(command -v labby 2>/dev/null || true)
    # The same bytes under another name or link are this version.
    if [ -n "$found_labby" ] &&
        [ "$(binary_sha256 "$found_labby" 2>/dev/null)" = "$(binary_sha256 "$INSTALL_DIR/labby")" ]; then
        return 0
    fi
    say ""
    if [ -z "$found_labby" ]; then
        say "NOTE: $INSTALL_DIR is not on your PATH. Add it, e.g.:"
    else
        say "NOTE: running labby starts $found_labby, not $INSTALL_DIR/labby."
        say "Remove that copy, or put $INSTALL_DIR first on your PATH, e.g.:"
    fi
    say "  export PATH=\"$INSTALL_DIR:\$PATH\""
}

main() {
    validate_release_channel
    if [ -n "$DOWNLOAD_TO" ]; then
        # Never from source: that could only be a build for this system.
        ALLOW_SOURCE_FALLBACK=0
        install_from_release || fail "could not download the release"
        return 0
    fi
    [ -z "$TARGET" ] || fail "LABBY_INSTALL_TARGET needs LABBY_INSTALL_DOWNLOAD_TO"
    print_banner
    say "[1/2] Install verified Labby binary"
    acquire_transaction_lock
    if [ -d "$ACTIVATION_JOURNAL" ]; then
        recover_activation || fail "activation recovery FAILED; journal retained at $ACTIVATION_JOURNAL"
    fi
    check_expected_installation
    if [ "$RECOVER_ONLY" = "1" ]; then
        return 0
    fi
    if [ "$ROLLBACK" = "1" ]; then
        rollback_offline
        note_labby_on_path
        say ""
        say "labby restored: $("$INSTALL_DIR/labby" --version 2>/dev/null || echo "$INSTALL_DIR/labby")"
        return 0
    fi
    if [ -n "$LOCAL_BINARY" ]; then
        install_local_binary
    elif [ -n "$LOCAL_SHA256" ]; then
        fail "LABBY_INSTALL_LOCAL_SHA256 requires LABBY_INSTALL_LOCAL_BINARY"
    elif install_from_release; then
        :
    elif [ "$ALLOW_SOURCE_FALLBACK" != "1" ]; then
        fail "could not install: release install failed and LABBY_ALLOW_SOURCE_FALLBACK=$ALLOW_SOURCE_FALLBACK disables source fallback.
Choose a supported prebuilt release or re-run with LABBY_ALLOW_SOURCE_FALLBACK=1 to build from source."
    elif install_from_source; then
        :
    else
        fail "could not install: no prebuilt release for $(uname -s)/$(uname -m) and no cargo toolchain found.
Install a Rust toolchain (https://rustup.rs) and re-run, or build from a clone:
  git clone https://github.com/${REPO} && cd labby && cargo install --path crates/labby --bin labby --all-features"
    fi

    note_labby_on_path

    say ""
    say "labby installed: $("$INSTALL_DIR/labby" --version 2>/dev/null || echo "$INSTALL_DIR/labby")"

    # The setup process may elevate and may itself install/restart services. Do
    # not hold the binary activation lock across that independent transaction.
    release_transaction_lock
    run_first_run_setup
}

# Everything that cleanup calls is defined by now.
trap cleanup EXIT
trap 'stop_on_signal HUP' HUP
trap 'stop_on_signal INT' INT
trap 'stop_on_signal PIPE' PIPE
trap 'stop_on_signal TERM' TERM
main "$@"
