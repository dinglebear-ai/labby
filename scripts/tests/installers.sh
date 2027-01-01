#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

# Opt-in live smoke test (no installation, no credentials, no release artifacts).
# Keep separate from deterministic fixtures so GitHub outages do not break CI.
if [ "${1:-}" = --live-release-discovery ]; then
    python3 - "$repo_root/scripts/install.sh" <<'PYTHON'
import os, pathlib, re, subprocess, sys, tempfile

source = pathlib.Path(sys.argv[1]).read_text()
def function(name):
    start = source.index("\n" + name + "() {") + 1
    return source[start:source.index("\n}", start) + 2]

start = source.index("\nensure_discovery_parser() {") + 1
end = source.index("\n}", source.index("\nlatest_release_with_asset() {")) + 2
script = "\n".join([
    'say() { printf "%s\\n" "$*" >&2; }',
    'fail() { say "$*"; exit 1; }',
    function("sha256_check"),
    source[start:end],
    'REPO=dinglebear-ai/labby',
    'CHANNEL=stable',
    'latest_release_with_asset lab-aarch64-apple-darwin.tar.gz "$1"',
])
with tempfile.TemporaryDirectory() as tmp:
    env = dict(os.environ, GH_TOKEN="invalid", GITHUB_TOKEN="invalid")
    result = subprocess.run(
        ["/bin/sh", "-c", script, "smoke", tmp], env=env,
        text=True, stdout=subprocess.PIPE, check=True, timeout=230,
    )
    tag = result.stdout.strip()
    if not re.fullmatch(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", tag):
        raise SystemExit("live release discovery returned no canonical stable tag")
    print("Anonymous live release discovery:", tag)
PYTHON
    exit
fi

test_root=$(mktemp -d)
# Exercise the real JSON parser against deterministic curl fixtures.
LABBY_TEST_REAL_JQ=$(command -v jq)
export LABBY_TEST_REAL_JQ
LABBY_TEST_PYTHON=$(command -v python3)
export LABBY_TEST_PYTHON
cleanup_tests() {
    local rc=$?
    if [ "$rc" -ne 0 ]; then tail -n 20 "$test_root"/verifier-*/err 2>/dev/null || true; fi
    rm -rf "$test_root"
}
trap cleanup_tests EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

assert_contains() {
    local file=$1 expected=$2
    grep -Fq -- "$expected" "$file" || fail "$file did not contain: $expected"
}

file_mode() {
    if stat -c '%a' "$1" >/dev/null 2>&1; then
        stat -c '%a' "$1"
    else
        stat -f '%Lp' "$1"
    fi
}

make_release() {
    # $4 replaces the generated program, which reports its tag as a version.
    local fixtures=$1 tag=$2 body=$3 program=${4:-}
    local release_dir="$fixtures/releases/$tag"
    local archive_root="$test_root/archive-$tag"
    mkdir -p "$release_dir" "$archive_root"
    [ -n "$program" ] || printf -v program '#!/bin/sh\n[ "${1:-}" != --version ] || { echo "labby %s"; exit 0; }\nprintf "%%s\\n" %q\n' "${tag#v}" "$body"
    printf '%s' "$program" >"$archive_root/labby"
    chmod 755 "$archive_root/labby"
    tar -czf "$release_dir/lab-x86_64-unknown-linux-gnu.tar.gz" -C "$archive_root" labby
    shasum -a 256 "$release_dir/lab-x86_64-unknown-linux-gnu.tar.gz" |
        awk '{print $1 "  lab-x86_64-unknown-linux-gnu.tar.gz"}' \
            >"$release_dir/lab-x86_64-unknown-linux-gnu.tar.gz.sha256"
}

make_fake_tools() {
    local bin=$1 fixtures=$2
    mkdir -p "$bin"
    ln -sf "$LABBY_TEST_REAL_JQ" "$bin/jq"
    cat >"$bin/uname" <<'EOF'
#!/bin/sh
case "${1:-}" in
  -s) echo Linux ;;
  -m) echo x86_64 ;;
  *) echo Linux ;;
esac
EOF
    cat >"$bin/curl" <<'EOF'
#!/bin/sh
out=
url=
write_status=
first_argument=${1:-}
request_auth=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o) out=$2; shift 2 ;;
        -w|--write-out) write_status=1; shift 2 ;;
        --header|-H) case "$2" in [Aa]uthorization:*) request_auth=1 ;; esac; shift 2 ;;
        -*) shift ;;
        *) url=$1; shift ;;
    esac
done
[ -z "${LABBY_TEST_CURL_LOG:-}" ] || printf '%s\n' "$url" >>"$LABBY_TEST_CURL_LOG"
case "$url" in
    *.sigstore.jsonl)
        if [ -n "${LABBY_TEST_BUNDLE_FAILURE:-}" ]; then
            [ -z "$write_status" ] || printf '%s' "${LABBY_TEST_BUNDLE_HTTP:-000}"
            exit "$LABBY_TEST_BUNDLE_FAILURE"
        fi
        ;;
esac
case "$url" in
    */cli/cli/releases/download/v2.102.0/gh_2.102.0_linux_amd64.tar.gz) source_path="$LABBY_TEST_FIXTURES/verifier.tar.gz" ;;
    */cli/cli/releases/download/v2.102.0/gh_2.102.0_macOS_arm64.zip) source_path="$LABBY_TEST_FIXTURES/verifier.zip" ;;
    */jqlang/jq/releases/download/jq-1.8.2/jq-linux-amd64) source_path="$LABBY_TEST_FIXTURES/jq" ;;
    https://api.github.com/repos/*/releases\?per_page=100\&page=*)
        # Discovery must disable curl configuration and never supply credentials.
        [ "$first_argument" = -q ] && [ "$request_auth" -eq 0 ] || exit 97
        if [ -n "${LABBY_TEST_API_HANG:-}" ]; then
            printf '%s\n' "$$" >"$LABBY_TEST_API_HANG"
            exec "$LABBY_TEST_PYTHON" -c 'import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(30)'
        fi
        if [ -n "${LABBY_TEST_API_STATUS:-}" ]; then
            [ -z "$write_status" ] || printf '%s' "$LABBY_TEST_API_STATUS"
            exit "${LABBY_TEST_API_EXIT:-22}"
        fi
        page=${url##*page=}
        source_path="$LABBY_TEST_FIXTURES/releases.json"
        if [ "$page" != 1 ]; then source_path="$LABBY_TEST_FIXTURES/releases-$page.json"; fi
        ;;
    */releases/download/*)
        suffix=${url#*/releases/download/}
        source_path="$LABBY_TEST_FIXTURES/releases/$suffix"
        ;;
    *) exit 22 ;;
esac
[ -f "$source_path" ] || { [ -z "$write_status" ] || printf 404; exit 22; }
if [ -n "$out" ]; then cp "$source_path" "$out"; else cat "$source_path"; fi
[ -z "$write_status" ] || printf 200
EOF
    cat >"$bin/gh" <<'EOF'
#!/bin/sh
[ -z "${LABBY_TEST_GH_LOG:-}" ] || printf '%s\n' "$*" >>"$LABBY_TEST_GH_LOG"
case "$*" in
  "--version") echo "gh version 2.102.0"; exit 0 ;;
  "attestation verify "*) exit 0 ;;
  "auth status --hostname github.com") exit 0 ;;
  "api "*) exit 97 ;; # Public discovery must never invoke gh api.
  *) exit 64 ;;
esac
EOF
    cat >"$bin/sync" <<'EOF'
#!/bin/sh
if [ -n "${LABBY_TEST_SYNC_LOG:-}" ]; then printf 'sync\n' >>"$LABBY_TEST_SYNC_LOG"; fi
if [ -n "${LABBY_TEST_SYNC_HOLD:-}" ] && [ ! -e "$LABBY_TEST_SYNC_HOLD.release" ]; then
    : >"$LABBY_TEST_SYNC_HOLD.ready"
    while [ ! -e "$LABBY_TEST_SYNC_HOLD.release" ]; do sleep 0.02; done
fi
[ -z "${LABBY_TEST_SYNC_FAIL:-}" ]
EOF
    chmod 755 "$bin/uname" "$bin/curl" "$bin/gh" "$bin/sync"
}

test_bundle_transport_failures_never_select_legacy_auth() {
    local case_root="$test_root/bundle-transport" fixtures="$test_root/bundle-transport/fixtures"
    local fake_bin="$case_root/bin" home="$case_root/home" http status
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    for pair in 403:22 500:22 000:60 000:28 200:18 403:56 000:56; do
        http=${pair%:*}; status=${pair#*:}
        : >"$case_root/curl.log"; : >"$case_root/gh.log"
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
            LABBY_TEST_BUNDLE_HTTP="$http" LABBY_TEST_BUNDLE_FAILURE="$status" \
            LABBY_TEST_CURL_LOG="$case_root/curl.log" LABBY_TEST_GH_LOG="$case_root/gh.log" \
            >"$case_root/out" 2>"$case_root/err"; then
            fail "bundle transport $pair accepted"
        fi
        assert_contains "$case_root/err" 'refusing authenticated fallback'
        if grep -q 'auth status' "$case_root/gh.log"; then fail "bundle $pair attempted authentication"; fi
        if grep -E '/lab-x86_64-unknown-linux-gnu.tar.gz$' "$case_root/curl.log"; then fail "bundle $pair downloaded executable"; fi
    done
}

test_installers_share_a_process_level_transaction_lock() {
    local case_root="$test_root/transaction-lock" fixtures="$test_root/transaction-lock/fixtures"
    local fake_bin="$test_root/transaction-lock/fake-bin" home="$test_root/transaction-lock/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    mkdir -p "$home/bin/.labby-install/transaction-lock"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        >"$case_root/starting.out" 2>"$case_root/starting.err"; then
        fail "installer reclaimed a transaction lock before its owner was published"
    fi
    assert_contains "$case_root/starting.err" "another Labby installation is starting"
    rm -rf "$home/bin/.labby-install/transaction-lock"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        LABBY_TEST_SYNC_HOLD="$case_root/hold" >"$case_root/first.out" 2>"$case_root/first.err" &
    first=$!
    for _ in $(seq 1 200); do [ -e "$case_root/hold.ready" ] && break; sleep 0.02; done
    [ -e "$case_root/hold.ready" ] || fail "first installer never acquired the transaction lock"
    # The lock names its owner and when that process started.
    python3 - "$home/bin/.labby-install/transaction-lock" <<'PYTHON'
import pathlib, sys
lock = pathlib.Path(sys.argv[1])
owner, _, started = (lock / "started").read_text().strip().partition(" ")
assert owner == (lock / "pid").read_text().strip() and started, "the lock does not say when its owner started"
stat = pathlib.Path("/proc", owner, "stat")
if stat.exists():
    assert started == stat.read_text().rpartition(")")[2].split()[19], f"wrong start time {started}"
PYTHON
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        >"$case_root/second.out" 2>"$case_root/second.err"; then
        fail "concurrent installer entered the shared transaction"
    fi
    assert_contains "$case_root/second.err" "another Labby installation is running"
    : >"$case_root/hold.release"
    wait "$first"
    [ "$($home/bin/labby)" = release-v1 ] || fail "lock owner did not complete normally"
}

test_artifact_retention_keeps_only_current_and_rollback() {
    local case_root="$test_root/artifact-retention" fixtures="$test_root/artifact-retention/fixtures"
    local fake_bin="$test_root/artifact-retention/fake-bin" home="$test_root/artifact-retention/home"
    mkdir -p "$fixtures" "$home"
    for version in 1 2 3 4; do make_release "$fixtures" "v$version.0.0" "release-v$version"; done
    make_fake_tools "$fake_bin" "$fixtures"
    for version in 1 2 3 4; do run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION="v$version.0.0" >/dev/null 2>&1; done
    [ "$(find "$home/bin/.labby-install/artifacts" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d ' ')" = 2 ] || fail "artifact history is not bounded to current plus rollback"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >/dev/null 2>&1
    [ "$($home/bin/labby)" = release-v3 ] || fail "bounded retention broke offline rollback"
}

test_install_removes_only_retired_tailcat_companions() {
    local case_root="$test_root/retired-companions"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home" artifact
    mkdir -p "$fixtures" "$home/bin/tailcat"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    printf 'mine' > "$home/bin/tailcat/notes"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >/dev/null 2>&1
    [ -f "$home/bin/tailcat/notes" ] || fail "installer removed an unrelated tailcat directory"
    rm "$home/bin/tailcat/notes"
    printf '{}' > "$home/bin/tailcat/manifest.json"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >/dev/null 2>&1
    [ ! -e "$home/bin/tailcat" ] || fail "installer kept retired tailcat companions"

    # A rollback to a release that shipped companions brings them back.
    artifact=$(find "$home/bin/.labby-install/artifacts" -mindepth 1 -maxdepth 1 -type d)
    mkdir "$artifact/tailcat"
    printf '{}' > "$artifact/tailcat/manifest.json"
    make_release "$fixtures" v2.0.0 release-v2
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 >/dev/null 2>&1
    [ ! -e "$home/bin/tailcat" ] || fail "upgrade restored retired tailcat companions"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >/dev/null 2>&1
    [ "$("$home/bin/labby")" = release-v1 ] || fail "rollback did not restore the prior binary"
    [ -f "$home/bin/tailcat/manifest.json" ] || fail "rollback did not restore the prior release's companions"
}

test_durability_barrier_failure_prevents_activation() {
    local case_root="$test_root/durability" fixtures="$test_root/durability/fixtures"
    local fake_bin="$test_root/durability/fake-bin" home="$test_root/durability/home"
    mkdir -p "$fixtures" "$home/bin"
    make_release "$fixtures" v2.0.0 release-v2
    make_fake_tools "$fake_bin" "$fixtures"
    printf '#!/bin/sh\necho sentinel\n' >"$home/bin/labby"; chmod 755 "$home/bin/labby"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 LABBY_TEST_SYNC_FAIL=1 >"$case_root/out" 2>"$case_root/err"; then
        fail "installer ignored a failed durability barrier"
    fi
    [ "$($home/bin/labby)" = sentinel ] || fail "durability failure changed the live binary"
    assert_contains "$case_root/err" "cannot durably flush installer transaction"
}

test_root_installer_is_self_contained_when_piped_from_arbitrary_cwd() {
    local case_root="$test_root/root-pipe"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home" "$case_root/cwd"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    (
        cd "$case_root/cwd"
        env -i HOME="$home" PATH="$fake_bin:/usr/bin:/bin" LABBY_TEST_FIXTURES="$fixtures" \
            LABBY_INSTALL_DIR="$home/bin" LABBY_INSTALL_REPO=example/labby \
            LABBY_INSTALL_VERSION=v1.0.0 LABBY_INSTALL_NO_SETUP=1 /bin/sh <"$repo_root/install.sh"
    )
    [ "$("$home/bin/labby")" = release-v1 ] || fail "piped root installer was not self-contained"
}

# A PATH containing required system tools, with no ambient gh. Removing the fake gh is
# not enough: GitHub-hosted runners ship a real /usr/bin/gh, which the
# installer would find next and then fail one probe later with a different
# message than the missing-tool one this case verifies.
make_path_without_gh() {
    local sysbin=$1 dir
    mkdir -p "$sysbin"
    for name in awk basename cat chmod cp curl date dirname env find grep gzip head id install kill ln mkdir mktemp mv ps readlink rm sed shasum sha256sum sleep sort stat sync tail tar tr uname unzip wc; do
        for dir in /usr/bin /bin /usr/sbin /sbin; do
            if [ -x "$dir/$name" ]; then ln -s "$dir/$name" "$sysbin/$name"; break; fi
        done
    done
}

test_pinned_verifier_bootstrap_handles_missing_old_and_corrupt_bytes() {
    local mode case_root fixtures fake_bin home sysbin digest
    for mode in missing old corrupt; do
        case_root="$test_root/verifier-$mode"; fixtures="$case_root/fixtures"; fake_bin="$case_root/fake-bin"; home="$case_root/home"; sysbin="$case_root/sysbin"
        mkdir -p "$fixtures" "$home" "$case_root/archive/gh_2.102.0_linux_amd64/bin"
        make_release "$fixtures" v1.0.0 release-v1
        make_fake_tools "$fake_bin" "$fixtures"
        { printf '#!/bin/sh\n: >"$HOME/verifier-executed"\n'; tail -n +2 "$fake_bin/gh"; } >"$case_root/archive/gh_2.102.0_linux_amd64/bin/gh"
        tar -czf "$fixtures/verifier.tar.gz" -C "$case_root/archive" gh_2.102.0_linux_amd64/bin/gh
        digest=$(shasum -a 256 "$fixtures/verifier.tar.gz" | awk '{print $1}')
        fixture_installer="$case_root/installer.sh"
        # Substitute a deterministic fixture digest in a private COPY, never production trust policy.
        sed "s/bb766f710eef8ede859c18578c72c327597cd4c8a85b06001b1f3843c6019386/$digest/g" "$repo_root/scripts/install.sh" >"$fixture_installer"
        printf '{"fixture":"signed"}\n' >"$fixtures/releases/v1.0.0/lab-x86_64-unknown-linux-gnu.tar.gz.sigstore.jsonl"
        if [ "$mode" = old ]; then
            printf '#!/bin/sh\ncase "$*" in "--version") echo "gh version 2.101.0";; *) exit 97;; esac\n' >"$fake_bin/gh"
        else
            rm "$fake_bin/gh"
        fi
        make_path_without_gh "$sysbin"
        if [ "$mode" = corrupt ]; then
            printf 'corruption' >>"$fixtures/verifier.tar.gz"
            mkdir -p "$home/bin"; printf '#!/bin/sh\necho original\n' >"$home/bin/labby"; chmod 755 "$home/bin/labby"
            if run_installer "$home" "$fixtures" "$fake_bin" PATH="$fake_bin:$sysbin" LABBY_INSTALL_VERSION=v1.0.0 LABBY_TEST_CURL_LOG="$case_root/curl.log" >"$case_root/out" 2>"$case_root/err"; then fail "corrupt verifier was accepted"; fi
            assert_contains "$case_root/err" "Pinned verifier checksum FAILED"
            [ ! -e "$home/verifier-executed" ] || fail "corrupt downloaded code was executed"
            [ "$("$home/bin/labby")" = original ] || fail "bad verifier altered installation"
            ! grep -q '/example/labby/' "$case_root/curl.log" || fail "release downloaded with corrupt verifier"
        else
            run_installer "$home" "$fixtures" "$fake_bin" PATH="$fake_bin:$sysbin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>"$case_root/err" || { cat "$case_root/err" >&2; fail "valid pinned verifier bootstrap failed"; }
            [ "$("$home/bin/labby")" = release-v1 ] || fail "bootstrap did not install release"
            assert_contains "$case_root/err" "Bootstrapping pinned GitHub verifier"
        fi
    done
    unset fixture_installer
}

test_release_install_fails_before_download_without_gh() {
    local case_root="$test_root/missing-gh"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    local sysbin="$case_root/sysbin"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    rm "$fake_bin/gh"
    make_path_without_gh "$sysbin"
    if run_installer "$home" "$fixtures" "$fake_bin" PATH="$fake_bin:$sysbin" \
        LABBY_INSTALL_VERSION=v1.0.0 \
        LABBY_TEST_CURL_LOG="$case_root/curl.log" >"$case_root/out" 2>"$case_root/err"; then
        fail "release installer succeeded without GitHub CLI"
    fi
    assert_contains "$case_root/err" "verifier bootstrap failed"
    ! grep -q "/example/labby/" "$case_root/curl.log" || fail "release download preceded verifier bootstrap"
}

test_release_install_fails_before_download_without_gh_attestation_support() {
    local case_root="$test_root/old-gh"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    cat >"$fake_bin/gh" <<'EOF'
#!/bin/sh
exit 64
EOF
    chmod 755 "$fake_bin/gh"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        LABBY_TEST_CURL_LOG="$case_root/curl.log" >"$case_root/out" 2>"$case_root/err"; then
        fail "release installer succeeded with a GitHub CLI lacking attestation support"
    fi
    assert_contains "$case_root/err" "verifier bootstrap failed"
    ! grep -q "/example/labby/" "$case_root/curl.log" || fail "release download preceded verifier bootstrap"
}

test_legacy_release_requires_auth_before_archive_download() {
    local case_root="$test_root/unauthenticated-gh"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    cat >"$fake_bin/gh" <<'EOF'
#!/bin/sh
case "$*" in
  "--version") echo "gh version 2.102.0"; exit 0 ;;
  "attestation verify --help") exit 0 ;;
  "auth status --hostname github.com") exit 1 ;;
  *) exit 64 ;;
esac
EOF
    chmod 755 "$fake_bin/gh"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        LABBY_TEST_CURL_LOG="$case_root/curl.log" >"$case_root/out" 2>"$case_root/err"; then
        fail "release installer succeeded without authenticated GitHub CLI"
    fi
    assert_contains "$case_root/err" "GitHub CLI must be authenticated to fetch Labby release attestations"
    if grep -Ev '\.(sigstore\.jsonl|sha256)$' "$case_root/curl.log" | grep -q .; then
        fail "legacy installer downloaded archive bytes before requiring authentication"
    fi
}

test_a_release_that_does_not_exist_is_named_as_the_cause() {
    local case_root="$test_root/no-such-release" fixtures="$test_root/no-such-release/fixtures"
    local fake_bin="$case_root/bin" home="$case_root/home" status=0
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.1 \
        >"$case_root/out" 2>"$case_root/err" || status=$?
    [ "$status" -eq 4 ] || fail "a missing release exited with $status, not 4"
    assert_contains "$case_root/err" 'there is no release v1.0.1 with a build for Linux/x86_64'
    # Without a GitHub account too, where it stops before the archive.
    sed 's/ --hostname github.com") exit 0/ --hostname github.com") exit 1/' "$fake_bin/gh" >"$case_root/gh"
    install -m 755 "$case_root/gh" "$fake_bin/gh"
    status=0
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.1 \
        >"$case_root/out" 2>"$case_root/err" || status=$?
    [ "$status" -eq 4 ] || fail "a missing release exited with $status without an account, not 4"
    assert_contains "$case_root/err" 'there is no release v1.0.1'
    if grep -q 'must be authenticated' "$case_root/err"; then fail "a missing release asked for a GitHub account"; fi
    [ ! -e "$home/.local/bin/labby" ] || fail "a missing release installed something"
}

test_a_release_for_another_system_is_downloaded_and_not_installed() {
    local case_root="$test_root/download-to" fixtures="$test_root/download-to/fixtures"
    local fake_bin="$case_root/bin" home="$case_root/home" status=0 mac=lab-aarch64-apple-darwin.tar.gz
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    # One that would not run here.
    mkdir "$case_root/mac"
    echo 'a Mac program' >"$case_root/mac/labby"
    tar -czf "$fixtures/releases/v1.0.0/$mac" -C "$case_root/mac" labby
    (cd "$fixtures/releases/v1.0.0" && shasum -a 256 "$mac" >"$mac.sha256")
    for name in "$fixtures"/releases/v1.0.0/*.sigstore.jsonl; do [ ! -e "$name" ] || cp "$name" "$fixtures/releases/v1.0.0/$mac.sigstore.jsonl"; done
    set -- LABBY_INSTALL_VERSION=v1.0.0 LABBY_INSTALL_TARGET=aarch64-apple-darwin LABBY_INSTALL_DOWNLOAD_TO="$case_root/labby"
    run_installer "$home" "$fixtures" "$fake_bin" "$@" >"$case_root/out" 2>"$case_root/err" ||
        { cat "$case_root/err" >&2; fail "a release for another system was not downloaded"; }
    assert_contains "$case_root/err" 'GitHub provenance verified'
    [ "$(cat "$case_root/labby")" = 'a Mac program' ] || fail "another program was downloaded"
    [ ! -e "$home/.local" ] || fail "a download installed something"
    echo "$(printf '%064d' 0)  $mac" >"$fixtures/releases/v1.0.0/$mac.sha256"
    rm "$case_root/labby"
    if run_installer "$home" "$fixtures" "$fake_bin" "$@" >"$case_root/out" 2>"$case_root/err"; then fail "a wrong checksum was accepted"; fi
    [ ! -e "$case_root/labby" ] || fail "a download with a wrong checksum was kept"
    run_installer "$home" "$fixtures" "$fake_bin" "$@" LABBY_INSTALL_VERSION=v1.0.1 >"$case_root/out" 2>"$case_root/err" || status=$?
    [ "$status" -eq 4 ] || fail "a missing release exited with $status, not 4"
    assert_contains "$case_root/err" 'with a build for aarch64-apple-darwin'
    # Never something that could not run here in place of this Labby.
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 LABBY_INSTALL_TARGET=aarch64-apple-darwin >"$case_root/out" 2>"$case_root/err"; then fail "a program for another system was installed"; fi
    assert_contains "$case_root/err" 'LABBY_INSTALL_TARGET needs LABBY_INSTALL_DOWNLOAD_TO'
}

test_macos_legacy_404_still_requires_attestation() {
    local case_root="$test_root/macos-legacy-404"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        LABBY_TEST_BUNDLE_HTTP=404 LABBY_TEST_BUNDLE_FAILURE=56 \
        LABBY_TEST_GH_LOG="$case_root/gh.log" >"$case_root/out" 2>"$case_root/err"
    assert_contains "$case_root/gh.log" 'auth status --hostname github.com'
    assert_contains "$case_root/gh.log" 'attestation verify'
    assert_contains "$case_root/gh.log" '--source-ref refs/tags/v1.0.0'
}

test_public_bundle_verification_needs_no_account() {
    local case_root="$test_root/public-bundle"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    printf '%s\n' '{"signed":"fixture"}' >"$fixtures/releases/v1.0.0/lab-x86_64-unknown-linux-gnu.tar.gz.sigstore.jsonl"
    cat >"$fake_bin/gh" <<'EOF'
#!/bin/sh
case "$*" in
  "--version") echo "gh version 2.102.0"; exit 0 ;;
  "attestation verify --help") exit 0 ;;
  "auth "*) exit 99 ;;
esac
printf '%s\n' "$*" >>"$LABBY_TEST_GH_LOG"
case "$*" in
  "--version") echo "gh version 2.102.0"; exit 0 ;;
  *"--bundle "*"--repo example/labby"*"--signer-workflow example/labby/.github/workflows/release.yml"*"--source-ref refs/tags/v1.0.0"*"--deny-self-hosted-runners"*) exit "${LABBY_TEST_BUNDLE_FAIL:-0}" ;;
  *) exit 64 ;;
esac
EOF
    chmod 755 "$fake_bin/gh"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 LABBY_TEST_GH_LOG="$case_root/gh.log" >"$case_root/out" 2>"$case_root/err"
    assert_contains "$case_root/err" "GitHub provenance verified"
    assert_contains "$case_root/gh.log" "--bundle"
    # Invalid published bundles never fall back to authenticated API verification
    # or replace a previously installed binary.
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 LABBY_TEST_GH_LOG="$case_root/gh.log" LABBY_TEST_BUNDLE_FAIL=1 >"$case_root/failed-out" 2>"$case_root/failed-err"; then
        fail "invalid public bundle succeeded"
    fi
    assert_contains "$case_root/failed-err" "provenance verification FAILED"
    [ "$("$home/bin/labby")" = release-v1 ] || fail "failed verification changed installed binary"
}

test_latest_api_failure_never_uses_mutable_latest_download() {
    local case_root="$test_root/latest-api"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_fake_tools "$fake_bin" "$fixtures"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_TEST_CURL_LOG="$case_root/curl.log" \
        >"$case_root/out" 2>"$case_root/err"; then
        fail "latest resolution unexpectedly succeeded without an immutable tag"
    fi
    if [ -f "$case_root/curl.log" ] && grep -Fq '/releases/latest/download' "$case_root/curl.log"; then
        fail "installer used mutable releases/latest after API failure"
    fi
}

test_release_failure_matrix_preserves_existing_binary() {
    local case_root="$test_root/failure-matrix"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home/bin"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    printf '#!/bin/sh\necho sentinel\n' >"$home/bin/labby"; chmod 755 "$home/bin/labby"

    mv "$fixtures/releases/v1.0.0/lab-x86_64-unknown-linux-gnu.tar.gz" "$case_root/archive"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>"$case_root/err"; then
        fail "missing release asset unexpectedly succeeded"
    fi
    [ "$("$home/bin/labby")" = sentinel ] || fail "asset failure replaced existing binary"
    mv "$case_root/archive" "$fixtures/releases/v1.0.0/lab-x86_64-unknown-linux-gnu.tar.gz"

    mv "$fixtures/releases/v1.0.0/lab-x86_64-unknown-linux-gnu.tar.gz.sha256" "$case_root/sidecar"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>"$case_root/err"; then
        fail "missing checksum sidecar unexpectedly succeeded"
    fi
    assert_contains "$case_root/err" "require checksum verification"
    [ "$("$home/bin/labby")" = sentinel ] || fail "sidecar failure replaced existing binary"
    mv "$case_root/sidecar" "$fixtures/releases/v1.0.0/lab-x86_64-unknown-linux-gnu.tar.gz.sha256"

    printf 'not-a-digest  lab-x86_64-unknown-linux-gnu.tar.gz\n' \
        >"$fixtures/releases/v1.0.0/lab-x86_64-unknown-linux-gnu.tar.gz.sha256"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>"$case_root/err"; then
        cat "$case_root/err" >&2
        fail "malformed checksum unexpectedly succeeded"
    fi
    assert_contains "$case_root/err" "checksum verification FAILED"
    [ "$("$home/bin/labby")" = sentinel ] || fail "malformed checksum replaced existing binary"
}

test_checksum_ignores_sidecar_subject_and_hashes_requested_archive() {
    local case_root="$test_root/checksum-subject"
    local archive="$case_root/requested.tar.gz" other="$case_root/other.tar.gz" sidecar="$case_root/checksum"
    mkdir -p "$case_root"
    printf 'requested bytes' >"$archive"
    printf 'other bytes' >"$other"
    shasum -a 256 "$other" | awk '{print $1 "  other.tar.gz"}' >"$sidecar"
    sed '$d' "$repo_root/scripts/install.sh" >"$case_root/functions.sh"
    if (cd "$case_root" && . "$case_root/functions.sh"; sha256_check "$archive" "$sidecar"); then
        fail "checksum accepted the digest of the sidecar filename instead of the requested archive"
    fi
}

test_cached_artifact_is_rehashed_before_reuse() {
    local case_root="$test_root/cache-tamper"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >/dev/null 2>&1
    artifact=$(find "$home/bin/.labby-install/artifacts" -type f -name labby)
    printf '#!/bin/sh\necho tampered\n' >"$artifact"
    chmod 755 "$artifact"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        >"$case_root/out" 2>"$case_root/err"; then
        fail "installer reused a tampered cached artifact"
    fi
    assert_contains "$case_root/err" "cached artifact digest"
}

test_local_candidate_requires_and_records_exact_digest() {
    local case_root="$test_root/local"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home" "$fake_bin"
    make_fake_tools "$fake_bin" "$fixtures"
    local candidate="$case_root/labby"
    printf '#!/bin/sh\necho candidate\n' >"$candidate"; chmod 755 "$candidate"
    digest=$(shasum -a 256 "$candidate" | awk '{print $1}')
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_LOCAL_BINARY="$candidate" \
        LABBY_INSTALL_LOCAL_SHA256="$digest" LABBY_INSTALL_VERSION=v2.0.0 >/dev/null 2>&1
    [ "$("$home/bin/labby")" = candidate ] || fail "exact local candidate was not installed"
    assert_contains "$home/bin/.labby-install/receipt" "source=local"
    assert_contains "$home/bin/.labby-install/receipt" "sha256=$digest"
}

test_local_candidate_stages_once_before_verification() {
    local case_root="$test_root/local-toctou"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home" "$fake_bin"
    make_fake_tools "$fake_bin" "$fixtures"
    local candidate="$case_root/labby"
    printf '#!/bin/sh\necho original\n' >"$candidate"; chmod 755 "$candidate"
    digest=$(shasum -a 256 "$candidate" | awk '{print $1}')
    cat >"$fake_bin/sha256sum" <<'EOF'
#!/bin/sh
/usr/bin/shasum -a 256 "$1"
case "$1" in
  "$LABBY_TEST_MUTATE_PATH") printf '#!/bin/sh\necho mutated\n' >"$1"; chmod 755 "$1" ;;
esac
EOF
    chmod 755 "$fake_bin/sha256sum"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_LOCAL_BINARY="$candidate" \
        LABBY_INSTALL_LOCAL_SHA256="$digest" LABBY_INSTALL_VERSION=v2.0.0 \
        LABBY_TEST_MUTATE_PATH="$candidate" >/dev/null 2>&1
    [ "$("$home/bin/labby")" = original ] || fail "local candidate bytes changed after verification"
}

test_crash_recovery_restores_every_activation_boundary() {
    local boundary marker
    for marker in present absent; do
    for boundary in binary previous channel receipt; do
        local case_root="$test_root/crash-$marker-$boundary"
        local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
        mkdir -p "$fixtures" "$home"
        make_release "$fixtures" v1.0.0 release-v1
        make_release "$fixtures" v2.0.0-dev.1 release-v2
        make_fake_tools "$fake_bin" "$fixtures"
        run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >/dev/null 2>&1
        [ "$marker" != absent ] || rm "$home/bin/.labby-update-channel"
        cp "$home/bin/.labby-install/receipt" "$case_root/receipt.before"
        cat >"$fake_bin/mv" <<'EOF'
#!/bin/sh
destination=
for argument do destination=$argument; done
/bin/mv "$@" || exit
case "$destination:$LABBY_TEST_CRASH_BOUNDARY" in
  */bin/labby:binary|*/previous-receipt:previous|*/.labby-update-channel:channel|*/.labby-install/receipt:receipt)
    # This shim is invoked directly by the installer shell, so PPID is the
    # exact process whose abrupt death models the activation crash boundary.
    # Walking to its parent makes the fixture depend on wrapper/process timing.
    kill -9 "$PPID"
    ;;
esac
EOF
        chmod 755 "$fake_bin/mv"
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0-dev.1 LABBY_INSTALL_CHANNEL=dev \
            LABBY_TEST_CRASH_BOUNDARY="$boundary" >"$case_root/out" 2>"$case_root/err"; then
            fail "crash injection at $boundary unexpectedly succeeded"
        fi
        /bin/rm -f "$fake_bin/mv" "$fixtures/releases/v2.0.0-dev.1/lab-x86_64-unknown-linux-gnu.tar.gz"
        run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 \
            LABBY_TEST_CURL_LOG="$case_root/recovery-downloads" \
            >"$case_root/recovery.out" 2>"$case_root/recovery.err"
        [ ! -e "$case_root/recovery-downloads" ] || fail "recovery-only attempted network access"
        [ "$("$home/bin/labby")" = release-v1 ] || fail "recovery at $boundary did not restore binary"
        cmp "$case_root/receipt.before" "$home/bin/.labby-install/receipt" || fail "recovery at $boundary did not restore receipt"
        if [ "$marker" = present ]; then
            [ "$(cat "$home/bin/.labby-update-channel")" = stable ] || fail "recovery changed prior channel"
        else
            [ ! -e "$home/bin/.labby-update-channel" ] || fail "recovery invented prior channel marker"
        fi
        [ ! -e "$home/bin/.labby-install/activation-journal" ] || fail "recovery at $boundary retained completed journal"
    done
    done
}


test_interrupted_journal_cleanup_preserves_committed_files() {
    local mode
    for mode in recovery activation; do
        local case_root="$test_root/journal-cleanup-$mode"
        local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" case_home="$case_root/home"
        local journal="$case_home/bin/.labby-install/activation-journal"
        mkdir -p "$fixtures" "$case_home"
        make_release "$fixtures" v1.0.0 release-v1
        make_release "$fixtures" v2.0.0 release-v2
        make_fake_tools "$fake_bin" "$fixtures"
        run_installer "$case_home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >/dev/null 2>&1
        if [ "$mode" = recovery ]; then
            mkdir "$journal"
            cp "$case_home/bin/labby" "$journal/old-binary"
            cp "$case_home/bin/.labby-install/receipt" "$journal/old-receipt"
            : >"$journal/old-binary.present"
            : >"$journal/old-receipt.present"
            printf 'binary-activated\n' >"$journal/state"
            printf '#!/bin/sh\necho interrupted\n' >"$case_home/bin/labby"
        fi
        cat >"$fake_bin/rm" <<'EOF'
#!/bin/sh
set -eu
if [ "$*" = "-rf $LABBY_TEST_JOURNAL" ]; then
    # Interrupt recursive cleanup after deleting one backup-presence marker.
    # The durable state marker must already be retired before this starts.
    /bin/rm -f "$LABBY_TEST_JOURNAL/old-binary.present"
    kill -9 "$PPID"
    exit 137
fi
exec /bin/rm "$@"
EOF
        chmod 755 "$fake_bin/rm"
        if [ "$mode" = recovery ]; then
            if run_installer "$case_home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 \
                LABBY_TEST_JOURNAL="$journal" >"$case_root/out" 2>"$case_root/err"; then
                fail "recovery cleanup crash injection did not interrupt installer"
            fi
        elif run_installer "$case_home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 \
            LABBY_TEST_JOURNAL="$journal" >"$case_root/out" 2>"$case_root/err"; then
            fail "activation cleanup crash injection did not interrupt installer"
        fi
        /bin/rm -f "$fake_bin/rm"
        [ ! -e "$journal/state" ] || fail "cleanup began before retiring recovery marker"
        cp "$case_home/bin/labby" "$case_root/binary.committed"
        cp "$case_home/bin/.labby-install/receipt" "$case_root/receipt.committed"
        if [ "$mode" = activation ]; then
            cp "$case_home/bin/.labby-install/previous-receipt" "$case_root/previous.committed"
        fi
        run_installer "$case_home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 \
            LABBY_TEST_CURL_LOG="$case_root/downloads" >/dev/null 2>&1
        run_installer "$case_home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 \
            LABBY_TEST_CURL_LOG="$case_root/downloads" >/dev/null 2>&1
        cmp "$case_root/binary.committed" "$case_home/bin/labby" || fail "residual cleanup changed binary"
        cmp "$case_root/receipt.committed" "$case_home/bin/.labby-install/receipt" || fail "residual cleanup changed receipt"
        if [ "$mode" = activation ]; then
            cmp "$case_root/previous.committed" "$case_home/bin/.labby-install/previous-receipt" || fail "residual cleanup changed previous receipt"
            [ "$("$case_home/bin/labby")" = release-v2 ] || fail "committed activation was reverted"
        else
            [ "$("$case_home/bin/labby")" = release-v1 ] || fail "committed recovery was reverted"
        fi
        [ ! -e "$journal" ] || fail "residual journal retained after recovery"
        [ ! -e "$case_root/downloads" ] || fail "repeated recovery-only accessed network"
    done
}

test_recovery_failure_is_reported_and_journal_is_retained() {
    local case_root="$test_root/recovery-failure"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    local journal="$home/bin/.labby-install/activation-journal"
    mkdir -p "$fixtures" "$home/bin" "$journal"
    printf 'prepared\n' >"$journal/state"
    : >"$journal/old-binary.present"
    make_fake_tools "$fake_bin" "$fixtures"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v9.0.0 \
        >"$case_root/out" 2>"$case_root/err"; then
        fail "unrestorable activation journal unexpectedly succeeded"
    fi
    assert_contains "$case_root/err" "activation recovery FAILED"
    [ -d "$journal" ] || fail "failed recovery removed diagnostic journal"
}

test_unprepared_journal_never_changes_live_installation() {
    local case_root="$test_root/unprepared"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    local journal="$home/bin/.labby-install/activation-journal"
    mkdir -p "$fixtures" "$journal"
    printf '#!/bin/sh\necho known-good\n' >"$home/bin/labby"; chmod 755 "$home/bin/labby"
    printf 'known-good-receipt\n' >"$home/bin/.labby-install/receipt"
    printf 'partial staging' >"$journal/new-binary"
    make_fake_tools "$fake_bin" "$fixtures"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v9.0.0 >"$case_root/out" 2>"$case_root/err" || true
    [ "$("$home/bin/labby")" = known-good ] || fail "unprepared journal changed the live binary"
    assert_contains "$home/bin/.labby-install/receipt" "known-good-receipt"
    [ ! -d "$journal" ] || fail "unprepared journal was not discarded"
}

test_activation_failure_restores_binary_and_both_receipts() {
    local case_root="$test_root/activation"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_release "$fixtures" v2.0.0 release-v2
    make_fake_tools "$fake_bin" "$fixtures"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >/dev/null 2>&1
    cp "$home/bin/.labby-install/receipt" "$case_root/receipt.before"
    cat >"$fake_bin/mv" <<'EOF'
#!/bin/sh
destination=
for argument do destination=$argument; done
case "$destination" in
    */.labby-install/receipt)
        if [ ! -f "$LABBY_TEST_FAIL_ONCE" ]; then : >"$LABBY_TEST_FAIL_ONCE"; exit 9; fi
        ;;
esac
exec /bin/mv "$@"
EOF
    chmod 755 "$fake_bin/mv"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 \
        LABBY_TEST_FAIL_RECEIPT_PATH="$home/bin/.labby-install/receipt" \
        LABBY_TEST_FAIL_ONCE="$case_root/failed" >"$case_root/out" 2>"$case_root/err"; then
        fail "injected post-activation receipt failure unexpectedly succeeded"
    fi
    [ "$("$home/bin/labby")" = release-v1 ] || fail "activation failure did not restore the prior binary"
    cmp "$case_root/receipt.before" "$home/bin/.labby-install/receipt" || fail "activation failure changed current receipt"
    [ ! -f "$home/bin/.labby-install/previous-receipt" ] || fail "activation failure created prior receipt"
}

run_installer() {
    local home=$1 fixtures=$2 fake_bin=$3
    shift 3
    env -i \
        HOME="$home" \
        LABBY_TEST_REAL_JQ="$LABBY_TEST_REAL_JQ" \
        LABBY_TEST_PYTHON="$LABBY_TEST_PYTHON" \
        PATH="$fake_bin:/usr/bin:/bin:/usr/sbin:/sbin" \
        LABBY_TEST_FIXTURES="$fixtures" \
        LABBY_INSTALL_DIR="$home/bin" \
        LABBY_INSTALL_REPO="example/labby" \
        LABBY_INSTALL_NO_SETUP=1 \
        "$@" \
        /bin/sh "${fixture_installer:-$repo_root/scripts/install.sh}"
}

test_checksum_mismatch_fails_closed_and_preserves_prior_binary() {
    local case_root="$test_root/checksum"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home/bin"
    make_release "$fixtures" v1.0.0 release-v1
    printf '%064d  lab-x86_64-unknown-linux-gnu.tar.gz\n' 0 \
        >"$fixtures/releases/v1.0.0/lab-x86_64-unknown-linux-gnu.tar.gz.sha256"
    printf '#!/bin/sh\necho sentinel\n' >"$home/bin/labby"
    chmod 755 "$home/bin/labby"
    make_fake_tools "$fake_bin" "$fixtures"

    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        >"$case_root/out" 2>"$case_root/err"; then
        fail "checksum mismatch unexpectedly succeeded"
    fi

    [ "$("$home/bin/labby")" = sentinel ] || fail "checksum failure replaced prior binary"
    assert_contains "$case_root/err" "checksum verification FAILED"
}

test_latest_selects_newest_release_with_platform_asset() {
    local case_root="$test_root/latest"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    cat >"$fixtures/releases.json" <<'EOF'
[
  {
    "tag_name": "image-v9",
    "draft": false, "prerelease": false, "assets": [{"name": "labby-image.tar.gz"}]
  },
  {
    "tag_name": "v1.0.0",
    "draft": false, "prerelease": false, "assets": [{"name": "lab-x86_64-unknown-linux-gnu.tar.gz"}]
  }
]
EOF
    make_fake_tools "$fake_bin" "$fixtures"

    run_installer "$home" "$fixtures" "$fake_bin" >"$case_root/out" 2>"$case_root/err"

    [ "$("$home/bin/labby")" = release-v1 ] || fail "latest selected the wrong release"
    assert_contains "$case_root/err" "resolved latest binary release to v1.0.0"
}

test_release_channels() {
    local case_root="$test_root/channels"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 stable
    make_release "$fixtures" v2.0.0-dev.2 dev2
    make_release "$fixtures" v2.0.0-dev.10 dev10
    make_fake_tools "$fake_bin" "$fixtures"
    cat >"$fixtures/releases.json" <<'JSON'
[{"tag_name":"v2.0.0-dev.2","draft":false,"prerelease":true,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz","uploader":{"name":"nested"}}]},
{"tag_name":"v2.0.0-dev.10","draft":false,"prerelease":true,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]},
{"tag_name":"v99.0.0","draft":true,"prerelease":false,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]},
{"tag_name":"v98.0.0","draft":false,"prerelease":true,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]},
{"tag_name":"v99.0.0-dev.01","draft":false,"prerelease":true,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]},
{"tag_name":"v1.0.0","draft":false,"prerelease":false,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]}]
JSON
    run_installer "$home" "$fixtures" "$fake_bin" >"$case_root/out" 2>"$case_root/err"
    [ "$("$home/bin/labby")" = stable ] || fail "stable default selected prerelease"
    [ "$(cat "$home/bin/.labby-update-channel")" = stable ] || fail "stable marker missing"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_CHANNEL=dev >"$case_root/out" 2>"$case_root/err"
    [ "$("$home/bin/labby")" = dev10 ] || fail "dev ordering was not numeric"
    [ "$(cat "$home/bin/.labby-update-channel")" = dev ] || fail "dev marker missing"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>"$case_root/err"
    [ "$("$home/bin/labby")" = stable ] || fail "rollback did not restore stable binary"
    [ "$(cat "$home/bin/.labby-update-channel")" = stable ] || fail "rollback did not restore stable marker"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_CHANNEL=dev >"$case_root/out" 2>"$case_root/err"
    for pair in stable:v2.0.0-dev.2 dev:v1.0.0 dev:v2.0.0-dev.0 stable:v01.0.0 bogus:v1.0.0 "stable:$(printf 'v1.0.0\nforged=value')" "dev:$(printf 'v2.0.0-dev.1\r')"; do
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_CHANNEL="${pair%%:*}" LABBY_INSTALL_VERSION="${pair#*:}" >"$case_root/out" 2>"$case_root/err"; then
            fail "accepted channel/tag mismatch $pair"
        fi
        [ "$("$home/bin/labby")" = dev10 ] || fail "mismatch mutated installation"
    done
    python3 - "$fixtures" <<'PYTHON'
import json, pathlib, sys
root=pathlib.Path(sys.argv[1])
(root / "releases.json").write_text(json.dumps([{"tag_name":"image", "draft":False, "prerelease":False, "assets":[]}] * 100))
(root / "releases-2.json").write_text(json.dumps([{"tag_name":"v1.0.0", "draft":False, "prerelease":False, "assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]}]))
PYTHON
    run_installer "$home" "$fixtures" "$fake_bin" >"$case_root/out" 2>"$case_root/err"
    [ "$("$home/bin/labby")" = stable ] || fail "discovery did not paginate"
    printf '[]' >"$fixtures/releases.json"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_CHANNEL=dev >"$case_root/out" 2>"$case_root/err"; then fail "empty dev channel fell back"; fi
}

test_expected_installation_guard() {
    local case_root="$test_root/expected-state"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_fake_tools "$fake_bin" "$fixtures"
    make_release "$fixtures" v1.0.0 release-v1
    make_release "$fixtures" v2.0.0-dev.1 release-dev
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >/dev/null 2>&1
    cp "$home/bin/.labby-install/receipt" "$case_root/receipt.before"
    for condition in version channel empty partial; do
        local expected_version="labby 1.0.0" expected_channel=stable
        case "$condition" in version) expected_version=stale ;; channel) expected_channel=dev ;; empty) expected_version= ;; partial) expected_channel= ;; esac
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0-dev.1 LABBY_INSTALL_CHANNEL=dev \
            LABBY_INSTALL_EXPECTED_VERSION="$expected_version" LABBY_INSTALL_EXPECTED_CHANNEL="$expected_channel" >"$case_root/out" 2>"$case_root/err"; then fail "accepted stale/invalid expected state: $condition"; fi
        [ "$("$home/bin/labby")" = release-v1 ] || fail "guard changed binary"
        cmp "$case_root/receipt.before" "$home/bin/.labby-install/receipt" || fail "guard changed receipt"
        [ "$(cat "$home/bin/.labby-update-channel")" = stable ] || fail "guard changed marker"
    done
    rm "$home/bin/.labby-update-channel"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0-dev.1 LABBY_INSTALL_CHANNEL=dev \
        LABBY_INSTALL_EXPECTED_VERSION="labby 1.0.0" LABBY_INSTALL_EXPECTED_CHANNEL=stable >"$case_root/out" 2>"$case_root/err"
    [ "$("$home/bin/labby")" = release-dev ] || fail "matching guard blocked installation"
    [ "$(cat "$home/bin/.labby-update-channel")" = dev ] || fail "matching guard failed to publish new marker"
}

test_anonymous_discovery_fails_closed_and_ignores_tokens() {
    local case_root="$test_root/anonymous-discovery"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/bin" home="$case_root/home" pair
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    printf '%s\n' '[{"tag_name":"v1.0.0","draft":false,"prerelease":false,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]}]' >"$fixtures/releases.json"
    # Even an invalid inherited credential must not affect public metadata.
    run_installer "$home" "$fixtures" "$fake_bin" GH_TOKEN=invalid GITHUB_TOKEN=invalid \
        LABBY_TEST_GH_LOG="$case_root/gh.log" >"$case_root/out" 2>"$case_root/err"
    [ "$("$home/bin/labby")" = release-v1 ] || fail "anonymous discovery failed with inherited token"
    ! grep -q '^api ' "$case_root/gh.log" || fail "discovery invoked authenticated gh API"
    cp "$home/bin/.labby-install/receipt" "$case_root/receipt.before"
    for pair in 401:22 403:22 429:22 500:22 302:0; do
        if run_installer "$home" "$fixtures" "$fake_bin" \
            LABBY_TEST_API_STATUS="${pair%:*}" LABBY_TEST_API_EXIT="${pair#*:}" \
            >"$case_root/out" 2>"$case_root/err"; then
            fail "release discovery accepted HTTP $pair"
        fi
        cmp "$case_root/receipt.before" "$home/bin/.labby-install/receipt" || fail "API failure changed receipt"
    done
    for payload in '{"message":"rate limited"}' '[broken' '[] []' ''; do
        printf '%s' "$payload" >"$fixtures/releases.json"
        if run_installer "$home" "$fixtures" "$fake_bin" >"$case_root/out" 2>"$case_root/err"; then
            fail "malformed release catalog accepted"
        fi
        cmp "$case_root/receipt.before" "$home/bin/.labby-install/receipt" || fail "bad catalog changed receipt"
    done
}

test_pinned_jq_bootstrap_and_checksum() {
    local case_root="$test_root/jq-bootstrap"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/bin" home="$case_root/home" sysbin="$case_root/sysbin" digest
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_fake_tools "$fake_bin" "$fixtures"
    rm "$fake_bin/jq"
    make_path_without_gh "$sysbin"
    printf '%s\n' '[{"tag_name":"v1.0.0","draft":false,"prerelease":false,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]}]' >"$fixtures/releases.json"
    cat >"$fixtures/jq" <<'EOF'
#!/bin/sh
: >"$HOME/jq-executed"
exec "$LABBY_TEST_REAL_JQ" "$@"
EOF
    digest=$(shasum -a 256 "$fixtures/jq" | awk '{print $1}')
    local fixture_installer="$case_root/install.sh"
    sed "s/b1c22172dd303f3be49e935aa56aa48a8b7a46e0bc838b4997d3bb451495870f/$digest/g" "$repo_root/scripts/install.sh" >"$fixture_installer"
    run_installer "$home" "$fixtures" "$fake_bin" PATH="$fake_bin:$sysbin" >"$case_root/out" 2>"$case_root/err"
    [ -e "$home/jq-executed" ] || fail "verified parser was not executed"
    [ "$("$home/bin/labby")" = release-v1 ] || fail "verified parser bootstrap did not install"
    rm "$home/jq-executed"
    printf 'corruption' >>"$fixtures/jq"
    if run_installer "$home" "$fixtures" "$fake_bin" PATH="$fake_bin:$sysbin" >"$case_root/out" 2>"$case_root/err"; then
        fail "corrupt parser accepted"
    fi
    assert_contains "$case_root/err" "Pinned jq checksum FAILED"
    [ ! -e "$home/jq-executed" ] || fail "corrupt parser executed"
    [ "$("$home/bin/labby")" = release-v1 ] || fail "corrupt parser altered installation"
}

test_release_discovery_timeout() {
    local case_root="$test_root/api-timeout"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_fake_tools "$fake_bin" "$fixtures"
    # Shorten only the fixture's deadline; exercise the production watchdog and
    # verify its API child was reaped, rather than waiting thirty seconds in CI.
    local fixture_installer="$case_root/install.sh"
    sed 's/release_seconds" -lt 30/release_seconds" -lt 1/' "$repo_root/scripts/install.sh" >"$fixture_installer"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_TEST_API_HANG="$case_root/api.pid" >"$case_root/out" 2>"$case_root/err"; then
        fail "hung release API unexpectedly succeeded"
    fi
    [ -s "$case_root/api.pid" ] || fail "timeout fixture never started API child"
    if kill -0 "$(cat "$case_root/api.pid")" 2>/dev/null; then fail "timed-out API child survived installer"; fi
    [ ! -e "$home/bin/labby" ] || fail "API timeout mutated binary"
    [ ! -e "$home/bin/.labby-update-channel" ] || fail "API timeout mutated channel"
}

test_release_discovery_cancellation() {
    # Run the real request function in its own process group. A TERM-resistant
    # API cancels its waiting parent; cleanup must finish without its watchdog.
    python3 - "$repo_root/scripts/install.sh" "$test_root" <<'PYTHON'
import os, pathlib, signal, subprocess, sys
source = pathlib.Path(sys.argv[1]).read_text()
root = pathlib.Path(sys.argv[2]) / "api-cancellation"
root.mkdir()
api = root / "curl"
api.write_text("#!/usr/bin/env python3\nimport os, pathlib, signal, time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\npathlib.Path(__file__).with_suffix('.pid').write_text(str(os.getpid()))\nos.kill(os.getppid(), signal.SIGTERM)\ntime.sleep(30)\n")
api.chmod(0o755)
function = source[source.index("fetch_release_page() ("):source.index("\nlatest_release_with_asset()")]
script = root / "request.sh"
script.write_text(function + '\nPATH="$2:$PATH"\ndiscovery_dir="$2"\nREPO=fixture/labby\ndiscovery_page=1\ndiscovery_query=.\nfetch_release_page\n')
process = subprocess.Popen(["/bin/sh", str(script), str(api), str(root)], start_new_session=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
try:
    try:
        _, stderr = process.communicate(timeout=3)
    except subprocess.TimeoutExpired:
        raise AssertionError("cancelled release discovery did not terminate within 3 seconds")
    assert process.returncode != 0, "cancelled release discovery succeeded"
    pid = int(api.with_suffix('.pid').read_text())
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        pass
    else:
        raise AssertionError("cancelled API child survived request cleanup")
finally:
    try: os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError: pass
    process.wait()
PYTHON
}

test_receipt_and_offline_rollback_restore_exact_prior_binary() {
    local case_root="$test_root/rollback"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_release "$fixtures" v2.0.0 release-v2
    make_fake_tools "$fake_bin" "$fixtures"

    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >/dev/null 2>&1
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 >/dev/null 2>&1
    [ "$("$home/bin/labby")" = release-v2 ] || fail "second release was not active"

    receipt="$home/bin/.labby-install/receipt"
    [ -f "$receipt" ] || fail "installer did not retain a receipt"
    [ "$(file_mode "$receipt")" = 600 ] || fail "receipt is not owner-only"
    assert_contains "$receipt" "resolved_version=v2.0.0"
    assert_contains "$receipt" "source=release"

    rm -rf "$fixtures"
    run_installer "$home" "$case_root/offline" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 \
        >"$case_root/out" 2>"$case_root/err"
    [ "$("$home/bin/labby")" = release-v1 ] || fail "offline rollback did not restore prior binary"
    assert_contains "$receipt" "resolved_version=v1.0.0"
}

test_pinned_source_fallback_preserves_requested_tag() {
    local case_root="$test_root/source"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home" "$fake_bin"
    make_fake_tools "$fake_bin" "$fixtures"
    cat >"$fake_bin/cargo" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >"$LABBY_TEST_CARGO_ARGS"
root=
while [ "$#" -gt 0 ]; do
    if [ "$1" = --root ]; then root=$2; break; fi
    shift
done
mkdir -p "$root/bin"
printf '#!/bin/sh\necho source-v3\n' >"$root/bin/labby"
chmod 755 "$root/bin/labby"
EOF
    chmod 755 "$fake_bin/cargo"

    run_installer "$home" "$fixtures" "$fake_bin" \
        LABBY_INSTALL_VERSION=v3.0.0 \
        LABBY_ALLOW_SOURCE_FALLBACK=1 \
        LABBY_TEST_CARGO_ARGS="$case_root/cargo-args" >/dev/null 2>&1

    assert_contains "$case_root/cargo-args" "--tag v3.0.0"
    assert_contains "$home/bin/.labby-install/receipt" "requested_version=v3.0.0"
    assert_contains "$home/bin/.labby-install/receipt" "source=source"
}

test_latest_source_fallback_records_and_builds_resolved_revision() {
    local case_root="$test_root/source-latest"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$fixtures" "$home" "$fake_bin"
    make_fake_tools "$fake_bin" "$fixtures"
    cat >"$fake_bin/git" <<'EOF'
#!/bin/sh
echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa HEAD
EOF
    cat >"$fake_bin/cargo" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >"$LABBY_TEST_CARGO_ARGS"
root=
while [ "$#" -gt 0 ]; do
    if [ "$1" = --root ]; then root=$2; break; fi
    shift
done
mkdir -p "$root/bin"
printf '#!/bin/sh\necho source-latest\n' >"$root/bin/labby"
chmod 755 "$root/bin/labby"
EOF
    chmod 755 "$fake_bin/git" "$fake_bin/cargo"

    run_installer "$home" "$fixtures" "$fake_bin" \
        LABBY_ALLOW_SOURCE_FALLBACK=1 \
        LABBY_TEST_CARGO_ARGS="$case_root/cargo-args" >/dev/null 2>&1

    assert_contains "$case_root/cargo-args" "--rev aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    assert_contains "$home/bin/.labby-install/receipt" "resolved_version=rev:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
}

test_launchd_uses_stable_labby_home_not_installer_working_directory() {
    local case_root="$test_root/launchd"
    local fake_bin="$case_root/fake-bin" home="$case_root/home"
    local disposable="$case_root/disposable" labby_home="$home/durable-labby"
    mkdir -p "$fake_bin" "$home/.local/bin" "$disposable"
    printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"
    chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"

    (
        cd "$disposable"
        run_macos_service "$home" "$fake_bin" install LABBY_HOME="$labby_home" >/dev/null
    )

    plist="$home/Library/LaunchAgents/ai.dinglebear.labby.plist"
    assert_contains "$plist" "<string>${labby_home}</string>"
    python3 - "$plist" "$home" <<'PY'
import plistlib, sys
with open(sys.argv[1], "rb") as stream:
    plist = plistlib.load(stream)
assert plist["EnvironmentVariables"].get("HOME") == sys.argv[2], "LaunchAgent lost selected HOME"
PY
    if grep -Fq "<string>${disposable}</string>" "$plist"; then
        fail "LaunchAgent persisted the disposable installer directory"
    fi
    assert_contains "$plist" "<key>EnvironmentVariables</key>"
    assert_contains "$plist" "<key>LABBY_HOME</key>"
}

test_launchd_rejects_relative_binary_and_state_paths() {
    local case_root="$test_root/launchd-relative" fake_bin="$test_root/launchd/fake-bin"
    mkdir -p "$case_root"
    if env HOME="$case_root" PATH="$fake_bin:/usr/bin:/bin" LABBY_SERVICE_BIN=relative/labby \
        bash "$repo_root/scripts/install-macos-service.sh" install >"$case_root/out" 2>"$case_root/err"; then
        fail "launchd accepted a relative LABBY_SERVICE_BIN"
    fi
    assert_contains "$case_root/err" "LABBY_SERVICE_BIN must be an absolute path"
    if env HOME="$case_root" PATH="$fake_bin:/usr/bin:/bin" LABBY_STATE_DIR=relative/state \
        bash "$repo_root/scripts/install-macos-service.sh" install >"$case_root/out" 2>"$case_root/err"; then
        fail "launchd accepted a relative LABBY_STATE_DIR"
    fi
    assert_contains "$case_root/err" "LABBY_STATE_DIR must be an absolute path"
}

make_fake_launchd_tools() {
    local fake_bin=$1
    mkdir -p "$fake_bin"
    cat >"$fake_bin/uname" <<'EOF'
#!/bin/sh
echo Darwin
EOF
    cat >"$fake_bin/id" <<'EOF'
#!/bin/sh
echo 501
EOF
    cat >"$fake_bin/plutil" <<'EOF'
#!/bin/sh
grep -q '<plist version="1.0">' "$2"
EOF
    cat >"$fake_bin/curl" <<'EOF'
#!/bin/sh
for url in "$@"; do :; done
printf '%s\n' "$url" >>"$LABBY_TEST_HEALTH_URL_LOG"
[ "${LABBY_TEST_CURL_FAIL:-}" != 1 ] || exit 22
body='{"status":"ok","pid":4242,"uptime_s":1}'
printf '%s\n' "${LABBY_TEST_HEALTH_BODY-$body}"
EOF
    cat >"$fake_bin/launchctl" <<'EOF'
#!/bin/sh
command=$1
printf '%s\n' "$*" >>"$LABBY_TEST_LAUNCHCTL_LOG"
if [ "${LABBY_TEST_LAUNCHCTL_FAIL:-}" = "$command" ]; then
    if [ "${LABBY_TEST_LAUNCHCTL_FAIL_ONCE:-}" != 1 ] || [ ! -e "$LABBY_TEST_LAUNCHCTL_FAIL_MARKER" ]; then
        [ "${LABBY_TEST_LAUNCHCTL_FAIL_ONCE:-}" != 1 ] || : >"$LABBY_TEST_LAUNCHCTL_FAIL_MARKER"
        exit 71
    fi
fi
case "$command" in
  bootstrap) : >"$LABBY_TEST_LAUNCHCTL_STATE" ;;
  bootout) rm -f "$LABBY_TEST_LAUNCHCTL_STATE" ;;
  print)
    [ -f "$LABBY_TEST_LAUNCHCTL_STATE" ] || exit 113
    printf '%s = {\n' "$*"
    printf '\tendpoints = {\n\t\tpid = 7\n\t}\n'
    [ -z "${LABBY_TEST_JOB_PID-4242}" ] || printf '\tpid = %s\n' "${LABBY_TEST_JOB_PID-4242}"
    printf '}\n'
    ;;
  kickstart) [ -f "$LABBY_TEST_LAUNCHCTL_STATE" ] || exit 113 ;;
  *) exit 64 ;;
esac
EOF
    chmod 755 "$fake_bin"/*
}

run_macos_service() {
    local home=$1 fake_bin=$2 action=$3
    shift 3
    env HOME="$home" PATH="$fake_bin:/usr/bin:/bin" \
        LABBY_TEST_LAUNCHCTL_LOG="$home/launchctl.log" \
        LABBY_TEST_LAUNCHCTL_STATE="$home/launchctl.state" \
        LABBY_TEST_LAUNCHCTL_FAIL_MARKER="$home/launchctl.fail-marker" \
        LABBY_TEST_HEALTH_URL_LOG="$home/health-urls.log" \
        "$@" bash "$repo_root/scripts/install-macos-service.sh" "$action"
}

test_launchd_full_lifecycle_and_repeated_install() {
    local case_root="$test_root/launchd-lifecycle"
    local fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$home/.local/bin"
    printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"
    chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"

    run_macos_service "$home" "$fake_bin" install >/dev/null
    run_macos_service "$home" "$fake_bin" status >"$case_root/status"
    assert_contains "$case_root/status" "print gui/501/ai.dinglebear.labby"
    run_macos_service "$home" "$fake_bin" restart >/dev/null
    run_macos_service "$home" "$fake_bin" install >/dev/null
    [ "$(grep -c '^bootstrap ' "$home/launchctl.log")" = 2 ] || fail "repeated install did not bootstrap twice"
    [ "$(grep -c '^bootout ' "$home/launchctl.log")" = 1 ] || fail "repeated install did not unload exactly the loaded prior service"
    run_macos_service "$home" "$fake_bin" uninstall >/dev/null
    [ ! -e "$home/Library/LaunchAgents/ai.dinglebear.labby.plist" ] || fail "uninstall retained the plist"
    if run_macos_service "$home" "$fake_bin" status >"$case_root/out" 2>"$case_root/err"; then
        fail "status succeeded after uninstall"
    fi
}

test_launchd_restart_checks_the_installed_address() {
    local case_root="$test_root/launchd-restart-address"
    local fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$home/.local/bin"
    printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"
    chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"
    # Only the calls the script makes: -lint FILE, and -extract KEY xml1 -o - FILE.
    cat >"$fake_bin/plutil" <<'EOF'
#!/usr/bin/env python3
import plistlib, sys
with open(sys.argv[-1], "rb") as stream:
    plist = plistlib.load(stream)
if sys.argv[1] == "-extract":
    assert sys.argv[3:6] == ["xml1", "-o", "-"], sys.argv
    if sys.argv[2] not in plist:
        sys.exit(1)
    sys.stdout.buffer.write(plistlib.dumps(plist[sys.argv[2]]))
EOF
    cat >"$fake_bin/curl" <<'EOF'
#!/bin/sh
for argument; do url=$argument; done
[ "$url" = "$LABBY_TEST_HEALTH_URL" ] || exit 1
echo '{"status":"ok","pid":4242}'
EOF
    local plist="$home/Library/LaunchAgents/ai.dinglebear.labby.plist"
    local address='LABBY_TEST_HEALTH_URL=http://host&<name>:9123/health'

    run_macos_service "$home" "$fake_bin" install "$address" LABBY_TEST_HEALTH_ATTEMPTS=1 \
        LABBY_SERVICE_HOST='host&<name>' LABBY_SERVICE_PORT=9123 >/dev/null
    run_macos_service "$home" "$fake_bin" restart "$address" LABBY_TEST_HEALTH_ATTEMPTS=1 >/dev/null ||
        fail "restart did not check the installed address"
    run_macos_service "$home" "$fake_bin" restart "$address" LABBY_TEST_HEALTH_ATTEMPTS=1 \
        LABBY_SERVICE_HOST=127.0.0.2 LABBY_SERVICE_PORT=1 >/dev/null ||
        fail "restart preferred the environment over the installed address"

    # Edited arguments may join the option and its value, or leave options out.
    python3 - "$plist" <<'PY'
import plistlib, sys
with open(sys.argv[1], "rb") as stream:
    plist = plistlib.load(stream)
plist["ProgramArguments"] = [plist["ProgramArguments"][0], "serve", "--port=9200"]
with open(sys.argv[1], "wb") as stream:
    plistlib.dump(plist, stream, fmt=plistlib.FMT_BINARY)
PY
    run_macos_service "$home" "$fake_bin" restart LABBY_TEST_HEALTH_ATTEMPTS=1 \
        LABBY_TEST_HEALTH_URL=http://127.0.0.1:9200/health >/dev/null ||
        fail "restart did not read edited LaunchAgent arguments"
}

test_launchd_health_must_come_from_the_service() {
    local case_root="$test_root/launchd-health-owner"
    local fake_bin="$case_root/fake-bin" home="$case_root/home"
    local plist="$home/Library/LaunchAgents/ai.dinglebear.labby.plist"
    mkdir -p "$home/.local/bin"
    printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"; chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"
    # Process 4243 is a child of the launchd job, 4999 is unrelated.
    cat >"$fake_bin/ps" <<'EOF'
#!/bin/sh
for pid in "$@"; do :; done
case "$pid" in 4243) echo ' 4242' ;; 4999) echo '    1' ;; *) exit 1 ;; esac
EOF
    chmod 755 "$fake_bin/ps"

    local index=0
    local response
    for response in \
        'LABBY_TEST_HEALTH_BODY=<html>ok</html>' \
        'LABBY_TEST_HEALTH_BODY=' \
        'LABBY_TEST_HEALTH_BODY={"status":"ok","pid":7}' \
        'LABBY_TEST_HEALTH_BODY={"status":"ok","pid":42}' \
        'LABBY_TEST_HEALTH_BODY={"status":"ok","pid":4999,"uptime_s":4242}' \
        'LABBY_TEST_JOB_PID='; do
        index=$((index + 1))
        if run_macos_service "$home" "$fake_bin" install LABBY_TEST_HEALTH_ATTEMPTS=1 "$response" \
            >"$case_root/out" 2>"$case_root/err"; then
            fail "install accepted a health response from another process ($index)"
        fi
        assert_contains "$case_root/err" \
            "http://127.0.0.1:8765/health is answered by another process, not by gui/501/ai.dinglebear.labby"
        [ ! -e "$plist" ] || fail "failed first install retained the plist ($index)"
        [ ! -e "$home/launchctl.state" ] || fail "failed first install retained the launchd job ($index)"
    done

    # A launcher that keeps the server as a child process is still the service.
    run_macos_service "$home" "$fake_bin" install LABBY_TEST_HEALTH_ATTEMPTS=1 \
        'LABBY_TEST_HEALTH_BODY={"status":"ok","pid":4243}' >"$case_root/out"
    assert_contains "$case_root/out" "Labby macOS service is running: gui/501/ai.dinglebear.labby"

    if run_macos_service "$home" "$fake_bin" restart LABBY_TEST_HEALTH_ATTEMPTS=1 \
        'LABBY_TEST_HEALTH_BODY={"status":"ok","pid":4999}' >"$case_root/out" 2>"$case_root/err"; then
        fail "restart accepted a health response from another process"
    fi
    if grep -Fq 'service restarted' "$case_root/out"; then fail "failed restart reported success"; fi
}

test_launchd_health_wait_outlasts_a_stopping_process() {
    local case_root="$test_root/launchd-health-handover"
    local fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$home/.local/bin"
    printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"; chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"
    # The previous process answers once more, then nothing, then the new one.
    cat >"$fake_bin/curl" <<'EOF'
#!/bin/sh
echo check >>"$LABBY_TEST_HEALTH_URL_LOG"
case "$(grep -c . "$LABBY_TEST_HEALTH_URL_LOG")" in
  1) echo '{"status":"ok","pid":4999}' ;;
  2) exit 7 ;;
  *) echo '{"status":"ok","pid":4242}' ;;
esac
EOF
    printf '#!/bin/sh\necho 1\n' >"$fake_bin/ps"
    printf '#!/bin/sh\nexit 0\n' >"$fake_bin/sleep"
    chmod 755 "$fake_bin/curl" "$fake_bin/ps" "$fake_bin/sleep"
    run_macos_service "$home" "$fake_bin" install LABBY_TEST_HEALTH_ATTEMPTS=3 >"$case_root/out"
    assert_contains "$case_root/out" "Labby macOS service is running: gui/501/ai.dinglebear.labby"
    [ "$(grep -c . "$home/health-urls.log")" = 3 ] || fail "install did not wait for the new process"
}

test_launchd_health_wait_is_bounded() {
    local case_root="$test_root/launchd-health-wait"
    local fake_bin="$case_root/fake-bin" home="$case_root/home" checks
    mkdir -p "$home/.local/bin"
    printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"; chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"
    # Fail the test instead of waiting forever if the attempts are not counted.
    cat >"$fake_bin/sleep" <<'EOF'
#!/bin/sh
[ "$(wc -l <"$LABBY_TEST_HEALTH_URL_LOG")" -lt 40 ] || kill "$PPID"
EOF
    chmod 755 "$fake_bin/sleep"
    if run_macos_service "$home" "$fake_bin" install LABBY_TEST_CURL_FAIL=1 \
        >"$case_root/out" 2>"$case_root/err"; then
        fail "install succeeded without a healthy service"
    fi
    checks=$(wc -l <"$home/health-urls.log")
    [ "$checks" -eq 30 ] || fail "unhealthy install made $checks health checks instead of 30"
    assert_contains "$case_root/err" "Labby did not become healthy at http://127.0.0.1:8765/health"
    [ ! -e "$home/launchctl.state" ] || fail "unhealthy first install retained the launchd job"
}

test_launchd_health_url_reaches_the_bind_host() {
    local case_root="$test_root/launchd-health-url"
    local fake_bin="$case_root/fake-bin" home="$case_root/home" host expected
    mkdir -p "$home/.local/bin"
    printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"; chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"
    while read -r host expected; do
        rm -f "$home/health-urls.log"
        run_macos_service "$home" "$fake_bin" install LABBY_SERVICE_HOST="$host" LABBY_SERVICE_PORT=9123 \
            >"$case_root/out"
        [ "$(cat "$home/health-urls.log")" = "http://$expected:9123/health" ] || \
            fail "host $host was checked at $(cat "$home/health-urls.log")"
        assert_contains "$case_root/out" "health: http://$expected:9123/health"
        # The server itself still binds the configured host.
        assert_contains "$home/Library/LaunchAgents/ai.dinglebear.labby.plist" "<string>$host</string>"
    done <<'EOF'
127.0.0.1 127.0.0.1
localhost localhost
labby.local labby.local
::1 [::1]
[::1] [::1]
fd00::5 [fd00::5]
0.0.0.0 127.0.0.1
:: [::1]
[::] [::1]
EOF
}

test_launchd_plist_escapes_all_configured_xml_values() {
    local case_root="$test_root/launchd-xml"
    local fake_bin="$case_root/fake-bin" home="$case_root/home"
    local binary="$home/bin/labby&tool" labby_home="$home/state&<dir>" log_dir="$home/logs'&dir"
    mkdir -p "$(dirname "$binary")"
    printf '#!/bin/sh\nexit 0\n' >"$binary"; chmod 755 "$binary"
    make_fake_launchd_tools "$fake_bin"

    run_macos_service "$home" "$fake_bin" install \
        LABBY_SERVICE_BIN="$binary" LABBY_HOME="$labby_home" LABBY_STATE_DIR="$log_dir" \
        LABBY_SERVICE_HOST='host&<name>' LABBY_SERVICE_PORT='87&65' >/dev/null
    local plist="$home/Library/LaunchAgents/ai.dinglebear.labby.plist"
    assert_contains "$plist" 'labby&amp;tool'
    assert_contains "$plist" 'state&amp;&lt;dir&gt;'
    assert_contains "$plist" 'logs&apos;&amp;dir'
    assert_contains "$plist" 'host&amp;&lt;name&gt;'
    assert_contains "$plist" '87&amp;65'
}

test_launchd_propagates_launchctl_failures() {
    local command
    for command in bootstrap kickstart health; do
        local case_root="$test_root/launchd-fail-$command"
        local fake_bin="$case_root/fake-bin" home="$case_root/home"
        mkdir -p "$home/.local/bin"
        printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"; chmod 755 "$home/.local/bin/labby"
        make_fake_launchd_tools "$fake_bin"
        run_macos_service "$home" "$fake_bin" install >/dev/null
        local plist="$home/Library/LaunchAgents/ai.dinglebear.labby.plist"
        printf '\n<!-- prior -->\n' >>"$plist"
        local before
        before=$(shasum -a 256 "$plist" | awk '{print $1}')
        local -a failure_env=(LABBY_TEST_LAUNCHCTL_FAIL="$command" LABBY_TEST_LAUNCHCTL_FAIL_ONCE=1)
        if [[ "$command" == health ]]; then
            failure_env=(LABBY_TEST_CURL_FAIL=1 LABBY_TEST_HEALTH_ATTEMPTS=1)
        fi
        if run_macos_service "$home" "$fake_bin" install "${failure_env[@]}" \
            >"$case_root/out" 2>"$case_root/err"; then
            fail "install swallowed injected $command failure"
        fi
        [ "$(shasum -a 256 "$plist" | awk '{print $1}')" = "$before" ] || \
            fail "$command failure did not restore the prior plist"
        [ -e "$home/launchctl.state" ] || fail "$command failure did not reload the prior service"
    done

    local case_root="$test_root/launchd-fail-bootout"
    local fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$home/.local/bin"
    printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"; chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"
    run_macos_service "$home" "$fake_bin" install >/dev/null
    local plist="$home/Library/LaunchAgents/ai.dinglebear.labby.plist"
    local before
    before=$(shasum -a 256 "$plist" | awk '{print $1}')
    if run_macos_service "$home" "$fake_bin" install LABBY_TEST_LAUNCHCTL_FAIL=bootout \
        >"$case_root/out" 2>"$case_root/err"; then
        fail "install swallowed injected launchctl bootout failure"
    fi
    [ "$(shasum -a 256 "$plist" | awk '{print $1}')" = "$before" ] || \
        fail "bootout failure replaced the prior live plist"

    case_root="$test_root/launchd-fail-print"
    fake_bin="$case_root/fake-bin"; home="$case_root/home"
    mkdir -p "$home/.local/bin"
    printf '#!/bin/sh\nexit 0\n' >"$home/.local/bin/labby"; chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"
    run_macos_service "$home" "$fake_bin" install >/dev/null
    if run_macos_service "$home" "$fake_bin" restart LABBY_TEST_LAUNCHCTL_FAIL=print \
        >"$case_root/out" 2>"$case_root/err"; then
        fail "restart treated injected launchctl print failure as absence"
    fi
    [ "$(grep -c '^bootstrap ' "$home/launchctl.log")" = 1 ] || \
        fail "restart bootstrapped after a non-NotFound launchctl print failure"

    if run_macos_service "$home" "$fake_bin" status LABBY_TEST_LAUNCHCTL_FAIL=print \
        >"$case_root/status-out" 2>"$case_root/status-err"; then
        fail "status swallowed injected launchctl print failure"
    fi
    if grep -Fq 'is not loaded' "$case_root/status-err"; then
        fail "status misreported a non-NotFound launchctl failure as absence"
    fi
}

test_launchd_integrates_updates_after_health_check() {
    local case_root="$test_root/launchd-auto-update"
    local fake_bin="$case_root/fake-bin" home="$case_root/home"
    mkdir -p "$home/.local/bin"
    cat >"$home/.local/bin/labby" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$HOME/binary-calls"
EOF
    chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"
    run_macos_service "$home" "$fake_bin" install LABBY_SERVICE_AUTO_UPDATE=1 >/dev/null
    assert_contains "$home/Library/LaunchAgents/ai.dinglebear.labby.plist" '<string>--auto-update</string>'
    assert_contains "$home/binary-calls" 'update --auto-update disable'
    rm "$home/binary-calls"
    if run_macos_service "$home" "$fake_bin" install LABBY_SERVICE_AUTO_UPDATE=1 LABBY_TEST_CURL_FAIL=1 LABBY_TEST_HEALTH_ATTEMPTS=1 >"$case_root/out" 2>"$case_root/err"; then
        fail "unhealthy combined server install succeeded"
    fi
    [ ! -e "$home/binary-calls" ] || fail "retired updater before server became healthy"
    if run_macos_service "$home" "$fake_bin" install LABBY_SERVICE_AUTO_UPDATE=invalid >"$case_root/out" 2>"$case_root/err"; then
        fail "accepted invalid auto-update mode"
    fi

    local rollback_root="$test_root/launchd-auto-update-rollback"
    fake_bin="$rollback_root/fake-bin"; home="$rollback_root/home"
    mkdir -p "$home/.local/bin"
    cat >"$home/.local/bin/labby" <<'EOF'
#!/bin/sh
if [ "$*" = "update --auto-update disable" ]; then exit 23; fi
exit 0
EOF
    chmod 755 "$home/.local/bin/labby"
    make_fake_launchd_tools "$fake_bin"
    if run_macos_service "$home" "$fake_bin" install LABBY_SERVICE_AUTO_UPDATE=1 >"$rollback_root/out" 2>"$rollback_root/err"; then
        fail "scheduler handoff failure left the combined service installed"
    fi
    [ ! -e "$home/Library/LaunchAgents/ai.dinglebear.labby.plist" ] || fail "scheduler handoff failure retained the combined plist"
    [ ! -e "$home/launchctl.state" ] || fail "scheduler handoff failure retained the combined launchd job"
}

# The service needs no GitHub CLI: the update that it runs later fetches the
# pinned verifier itself, with nothing but the environment in the LaunchAgent.
test_macos_updates_without_gh_use_the_recorded_environment() {
    local case_root="$test_root/launchd-update-without-gh"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/fake-bin" home="$case_root/home" sysbin="$case_root/sysbin"
    local asset=lab-aarch64-apple-darwin.tar.gz member=gh_2.102.0_macOS_arm64/bin/gh
    local pin=da922c20d1792e5b2cbf375593d7a658acf034c12c84e007e71c76ef959c337e
    local release="$fixtures/releases/v2.0.0" plist digest gh_mode
    mkdir -p "$release" "$home/.local/bin" "$case_root/archive" "$case_root/$(dirname "$member")"
    printf '#!/bin/sh\necho installed\n' >"$home/.local/bin/labby"
    printf '#!/bin/sh\n[ "${1:-}" != --version ] || { echo "labby 2.0.0"; exit 0; }\necho release-v2\n' >"$case_root/archive/labby"
    chmod 755 "$home/.local/bin/labby" "$case_root/archive/labby"
    tar -czf "$release/$asset" -C "$case_root/archive" labby
    shasum -a 256 "$release/$asset" | awk -v name="$asset" '{print $1 "  " name}' >"$release/$asset.sha256"

    # The pinned verifier in this fixture is not signed in to GitHub.
    cat >"$case_root/$member" <<'EOF'
#!/bin/sh
case "$*" in
  "--version") echo "gh version 2.102.0" ;;
  "attestation verify --help") ;;
  "attestation verify "*) : >"$HOME/verifier-executed" ;;
  *) exit 1 ;;
esac
EOF
    python3 - "$fixtures/verifier.zip" "$case_root/$member" "$member" <<'PYTHON'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w") as archive:
    archive.write(sys.argv[2], sys.argv[3])
PYTHON
    digest=$(shasum -a 256 "$fixtures/verifier.zip" | awk '{print $1}')
    # Substitute the fixture digest in a private copy, never in the reviewed pins.
    sed "s/$pin/$digest/g" "$repo_root/scripts/install.sh" >"$case_root/installer.sh"
    assert_contains "$case_root/installer.sh" "$digest"

    make_path_without_gh "$sysbin"
    ln -s "$(command -v bash)" "$sysbin/bash"
    make_fake_launchd_tools "$fake_bin"
    run_macos_service "$home" "$fake_bin" install PATH="$fake_bin:$sysbin" LABBY_SERVICE_AUTO_UPDATE=1 \
        >"$case_root/service.out" 2>"$case_root/service.err" || {
        cat "$case_root/service.err" >&2
        fail "automatic updates could not be enabled without GitHub CLI"
    }
    plist="$home/Library/LaunchAgents/ai.dinglebear.labby.plist"
    assert_contains "$plist" '<string>--auto-update</string>'

    make_fake_tools "$fake_bin" "$fixtures"
    printf '#!/bin/sh\ncase "${1:-}" in -m) echo arm64 ;; *) echo Darwin ;; esac\n' >"$fake_bin/uname"
    for gh_mode in missing old; do
        if [ "$gh_mode" = missing ]; then
            rm "$fake_bin/gh"
        else
            printf '#!/bin/sh\ncase "$*" in "--version") echo "gh version 2.101.0" ;; *) exit 97 ;; esac\n' >"$fake_bin/gh"
            chmod 755 "$fake_bin/gh"
        fi

        # Without a public bundle the release needs a GitHub login. The update
        # stops before the archive and keeps the installed version.
        rm -rf "$release/$asset.sigstore.jsonl" "$case_root/curl.log"
        run_update_from_launch_agent "$plist" "$case_root/installer.sh" "$fixtures" "$case_root/curl.log" \
            >"$case_root/out" 2>"$case_root/err" && fail "release without a bundle was installed without a login ($gh_mode)"
        assert_contains "$case_root/err" "GitHub CLI must be authenticated"
        if grep -q "/$asset\$" "$case_root/curl.log"; then fail "archive was downloaded before the login check ($gh_mode)"; fi
        [ "$("$home/.local/bin/labby")" = installed ] || fail "stopped update changed the binary ($gh_mode)"
        [ ! -e "$home/verifier-executed" ] || fail "release without a bundle reached verification ($gh_mode)"

        printf '{"fixture":"signed"}\n' >"$release/$asset.sigstore.jsonl"
        run_update_from_launch_agent "$plist" "$case_root/installer.sh" "$fixtures" "$case_root/curl.log" \
            >"$case_root/out" 2>"$case_root/err" || { cat "$case_root/err" >&2; fail "update failed ($gh_mode)"; }
        assert_contains "$case_root/err" "Bootstrapping pinned GitHub verifier"
        [ -e "$home/verifier-executed" ] || fail "update did not run the pinned verifier ($gh_mode)"
        [ "$("$home/.local/bin/labby")" = release-v2 ] || fail "update did not install the release ($gh_mode)"
        rm -rf "$home/verifier-executed" "$home/.local/bin/.labby-install"
        printf '#!/bin/sh\necho installed\n' >"$home/.local/bin/labby"
    done
}

# Run installer $2 as the update job does: only the LaunchAgent's environment
# plus the variables that `labby serve --auto-update` sets for its installer.
run_update_from_launch_agent() {
    python3 - "$@" <<'PYTHON'
import os, plistlib, sys
plist, installer, fixtures, curl_log = sys.argv[1:]
with open(plist, "rb") as source:
    job = plistlib.load(source)
env = dict(job["EnvironmentVariables"])
env.update(
    LABBY_INSTALL_CHANNEL="stable", LABBY_INSTALL_VERSION="v2.0.0",
    LABBY_INSTALL_DIR=os.path.dirname(job["ProgramArguments"][0]),
    LABBY_INSTALL_REPO="example/labby", LABBY_INSTALL_NO_SETUP="1",
    LABBY_ALLOW_SOURCE_FALLBACK="0",
    LABBY_TEST_FIXTURES=fixtures, LABBY_TEST_CURL_LOG=curl_log,
)
os.chdir(job["WorkingDirectory"])
os.execve("/bin/sh", ["sh", installer], env)
PYTHON
}

test_failed_journal_retirement_preserves_backups() {
    local case_root="$test_root/retirement-failure"
    local fixtures fake_bin case_home
    fixtures="$case_root/fixtures"
    fake_bin="$case_root/tools"
    case_home="$case_root/home"
    mkdir -p "$fixtures" "$case_home"
    make_release "$fixtures" v1.0.0 release-v1
    make_release "$fixtures" v2.0.0 release-v2
    make_fake_tools "$fake_bin" "$fixtures"
    run_installer "$case_home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >/dev/null 2>&1
    cat > "$fake_bin/rm" <<'SH'
#!/bin/sh
if [ "$*" = "-f $LABBY_TEST_JOURNAL/state" ]; then
  exit 1
fi
if [ "$*" = "-rf $LABBY_TEST_JOURNAL" ]; then
  touch "$LABBY_TEST_CALLED"
  exit 1
fi
exec /bin/rm "$@"
SH
    chmod 755 "$fake_bin/rm"
    if run_installer "$case_home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 LABBY_TEST_JOURNAL="$case_home/bin/.labby-install/activation-journal" LABBY_TEST_CALLED="$case_root/recursive-called" > "$case_root/out" 2>&1; then
        fail "retirement failure unexpectedly succeeded"
    fi
    if [ -e "$case_root/recursive-called" ]; then
        fail "recursive journal deletion was attempted after state retirement failed"
    fi
    [ -f "$case_home/bin/.labby-install/activation-journal/old-binary.present" ] || fail "retirement failure lost rollback backup"
}

test_first_run_setup_forwards_options_and_propagates_failure() {
    local case_root="$test_root/first-run"
    local fixtures="$case_root/fixtures" fake_bin="$case_root/tools" case_home="$case_root/home"
    mkdir -p "$fixtures" "$case_home"
    make_fake_tools "$fake_bin" "$fixtures"
    cat > "$case_root/labby" <<'SH'
#!/bin/sh
if [ "$1" = "--version" ]; then echo 'labby 1.0.0'; exit 0; fi
printf '%s\n' "$@" > "$LABBY_TEST_SETUP_ARGS"
exit "${LABBY_TEST_SETUP_STATUS:-0}"
SH
    chmod 755 "$case_root/labby"
    local digest
    digest=$(shasum -a 256 "$case_root/labby" | awk '{print $1}')
    run_installer "$case_home" "$fixtures" "$fake_bin" \
        LABBY_INSTALL_LOCAL_BINARY="$case_root/labby" LABBY_INSTALL_LOCAL_SHA256="$digest" \
        LABBY_INSTALL_VERSION=v1.0.0 LABBY_INSTALL_NO_SETUP=0 \
        LABBY_SETUP_ROLE=server LABBY_SETUP_PUBLIC_URL=https://labby.example.com \
        LABBY_SETUP_AUTH=oauth LABBY_SETUP_OAUTH=google \
        LABBY_SETUP_DESKTOP=1 LABBY_SETUP_NO_BROWSER=1 \
        LABBY_TEST_SETUP_ARGS="$case_root/args" > "$case_root/out" 2>&1
    printf '%s\n' setup --role server --yes --deployment native --public-url https://labby.example.com \
        --auth oauth --oauth google --no-browser > "$case_root/expected"
    cmp "$case_root/expected" "$case_root/args" || fail 'setup options were not preserved'
    grep -Fq 'Ignoring LABBY_SETUP_DESKTOP' "$case_root/out" || fail 'the removed desktop option was dropped silently'
    if run_installer "$case_home" "$fixtures" "$fake_bin" \
        LABBY_INSTALL_LOCAL_BINARY="$case_root/labby" LABBY_INSTALL_LOCAL_SHA256="$digest" \
        LABBY_INSTALL_VERSION=v1.0.0 LABBY_INSTALL_NO_SETUP=0 \
        LABBY_SETUP_ROLE=server LABBY_TEST_SETUP_STATUS=23 \
        LABBY_TEST_SETUP_ARGS="$case_root/args" > "$case_root/failure" 2>&1; then
        fail 'failed first-run setup was reported as success'
    fi
}

test_recovery_copies_where_links_are_unsupported() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home copied-recovery
    make_release "$fixtures" v3.0.0 release-v3
    make_failing_tools "$fake_bin"
    printf '#!/bin/sh\nexit 1\n' >"$fake_bin/ln"; chmod 755 "$fake_bin/ln"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 \
        LABBY_TEST_FAIL_STATE=binary-activated >"$case_root/out" 2>"$case_root/err"; then
        fail "a failed activation was reported as success"
    fi
    assert_contains "$case_root/err" "interrupted installation transaction restored"
    [ "$("$home/bin/labby")" = release-v2 ] || fail "recovery did not copy the prior binary back"
}

# Wrap every tool the installer changes files with. LABBY_TEST_FAIL is a pattern
# for one call ("tool arguments"); LABBY_TEST_FAIL_SKIP lets that many matches
# through first; LABBY_TEST_BLOCK makes a later write to that path fail;
# LABBY_TEST_FAIL_STATE refuses to publish that activation state.
make_failing_tools() {
    local bin=$1 tool
    for tool in mkdir chmod mktemp install cp mv date sed tar sha256sum; do
        cat >"$bin/$tool" <<'EOF'
#!/bin/sh
tool=${0##*/}
destination=
for argument do destination=$argument; done
case "$tool $*" in
    $LABBY_TEST_FAIL)
        count=$(cat "$LABBY_TEST_FAIL_COUNT" 2>/dev/null || echo 0)
        echo $((count + 1)) >"$LABBY_TEST_FAIL_COUNT"
        [ "$count" -lt "${LABBY_TEST_FAIL_SKIP:-0}" ] || { echo "$tool: injected failure" >&2; exit 1; }
        ;;
esac
if [ "$tool" = mv ] && [ -n "${LABBY_TEST_FAIL_STATE:-}" ]; then
    case "$destination" in */state) [ "$(cat "$2")" != "$LABBY_TEST_FAIL_STATE" ] || exit 1 ;; esac
fi
for directory in /usr/bin /bin; do [ ! -x "$directory/$tool" ] || break; done
if [ "$tool" = sha256sum ] && [ ! -x "$directory/$tool" ]; then exec /usr/bin/shasum -a 256 "$@"; fi
"$directory/$tool" "$@" || exit
if [ "$tool" = mkdir ] && [ "$destination" = "${LABBY_TEST_BLOCK%/*}" ]; then
    /bin/mkdir "$destination/$(printf '%s' "${LABBY_TEST_BLOCK##*/}" | /usr/bin/sed "s/PID/$PPID/")"
fi
EOF
        chmod 755 "$bin/$tool"
    done
}

test_every_staging_step_stops_before_activation() {
    local case_root fixtures fake_bin home metadata pattern skip message block
    prepare_upgraded_home staging-steps
    make_release "$fixtures" v3.0.0 release-v3
    make_failing_tools "$fake_bin"
    while IFS='|' read -r pattern skip message; do
        rm -f "$case_root/count"
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 LABBY_TEST_FAIL="$pattern" \
            LABBY_TEST_FAIL_SKIP="$skip" LABBY_TEST_FAIL_COUNT="$case_root/count" >"$case_root/out" 2>"$case_root/err"; then
            fail "a failed '$pattern' was reported as success"
        fi
        assert_contains "$case_root/err" "injected failure"
        assert_contains "$case_root/err" "install.sh: $message"
        assert_upgraded_home_unchanged "a failed '$pattern'"
    done <<'EOF'
mktemp -d */labby.XXXXXX|0|cannot create a private temporary directory
mktemp -d */XXXXXX|0|cannot create a private temporary directory
mkdir -p */artifacts|0|cannot create
chmod 700 */.labby-install */artifacts|0|cannot protect
sha256sum *.tar.gz|1|cannot read lab-
sha256sum */labby|0|cannot read the new binary
mkdir -p */artifacts/*|0|cannot create
chmod 700 */artifacts/*|0|cannot protect
mktemp */artifacts/*|0|cannot stage the new binary
mv -f */artifacts/*|0|cannot store the new binary
mkdir */activation-journal|0|cannot create
chmod 700 */activation-journal|0|cannot protect
date *|0|cannot write the installation receipt
chmod 600 */activation-journal/receipt|0|cannot write the installation receipt
chmod 600 */new-previous|0|cannot stage the previous installation receipt
chmod 600 */new-channel|0|cannot stage the update channel marker
chmod 600 */.state.*|0|cannot record the prepared installation
mv -f */.state.*|0|cannot record the prepared installation
EOF
    while IFS='|' read -r block message; do
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 \
            LABBY_TEST_BLOCK="$metadata/$block" >"$case_root/out" 2>"$case_root/err"; then
            fail "a failed write to $block was reported as success"
        fi
        assert_contains "$case_root/err" "install.sh: $message"
        assert_upgraded_home_unchanged "a failed write to $block"
    done <<'EOF'
transaction-lock/pid|cannot record the installer lock
activation-journal/receipt|cannot write the installation receipt
activation-journal/old-binary.present|cannot back up the installed binary
activation-journal/channel-managed|cannot stage the update channel marker
activation-journal/new-channel|cannot stage the update channel marker
activation-journal/.state.PID|cannot record the prepared installation
EOF
}

test_failed_activation_state_restores_the_prior_installation() {
    local case_root fixtures fake_bin home metadata state
    prepare_upgraded_home failed-state
    make_release "$fixtures" v3.0.0 release-v3
    make_failing_tools "$fake_bin"
    for state in binary-activated previous-receipt-activated channel-activated receipt-activated; do
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 \
            LABBY_TEST_FAIL_STATE="$state" >"$case_root/out" 2>"$case_root/err"; then
            fail "an unrecorded $state state was reported as success"
        fi
        [ "$("$home/bin/labby")" = release-v2 ] || fail "an unrecorded $state state kept the new binary"
        cmp "$case_root/receipt.before" "$metadata/receipt" || fail "an unrecorded $state state changed the receipt"
        cmp "$case_root/previous.before" "$metadata/previous-receipt" || fail "an unrecorded $state state changed the previous receipt"
        [ ! -e "$metadata/activation-journal" ] || fail "an unrecorded $state state kept the journal"
    done
}

test_unreadable_receipt_never_prunes_artifacts() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home unreadable-receipt
    make_release "$fixtures" v3.0.0 release-v3
    make_failing_tools "$fake_bin"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 \
        LABBY_TEST_FAIL='sed *sha256=*' LABBY_TEST_FAIL_COUNT="$case_root/count" >"$case_root/out" 2>&1
    [ "$(find "$metadata/artifacts" -type f | wc -l | tr -d ' ')" = 3 ] || fail "an unreadable receipt pruned artifacts"
}

test_incomplete_release_list_is_not_used() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home incomplete-list
    printf '[{"tag_name":"v1.0.0","draft":false,"prerelease":false,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]}]' >"$fixtures/releases.json"
    cat >"$fake_bin/sed" <<'EOF'
#!/bin/sh
for directory in /usr/bin /bin; do [ ! -x "$directory/sed" ] || break; done
"$directory/sed" "$@" || exit
[ "$1" != 1d ]
EOF
    chmod 755 "$fake_bin/sed"
    if run_installer "$home" "$fixtures" "$fake_bin" >"$case_root/out" 2>"$case_root/err"; then
        fail "an incomplete release list selected a version"
    fi
    assert_contains "$case_root/err" "could not resolve a concrete latest release"
    assert_upgraded_home_unchanged "an incomplete release list"
}

test_failed_source_build_keeps_the_installed_binary() {
    local case_root fixtures fake_bin home metadata version
    prepare_upgraded_home failed-build
    printf '#!/bin/sh\necho aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa HEAD\n' >"$fake_bin/git"
    cat >"$fake_bin/cargo" <<'EOF'
#!/bin/sh
while [ "$1" != --root ]; do shift; done
mkdir -p "$2/bin"; printf partial >"$2/bin/labby"; exit 101
EOF
    chmod 755 "$fake_bin/git" "$fake_bin/cargo"
    for version in v3.0.0 latest; do
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION="$version" \
            LABBY_ALLOW_SOURCE_FALLBACK=1 >"$case_root/out" 2>"$case_root/err"; then
            fail "a failed source build of $version was installed"
        fi
        assert_contains "$case_root/err" "install.sh: source build failed"
        assert_upgraded_home_unchanged "a failed source build of $version"
    done
}

test_failed_companion_copy_leaves_no_partial_directory() {
    local case_root fixtures fake_bin home metadata prior
    prepare_upgraded_home failed-companions
    prior=$(sed -n 's/^artifact_sha256=//p' "$metadata/previous-receipt")
    mkdir "$metadata/artifacts/$prior/tailcat"
    printf '{}' >"$metadata/artifacts/$prior/tailcat/manifest.json"
    cat >"$fake_bin/cp" <<'EOF'
#!/bin/sh
[ "$1" != -Rp ] || { mkdir "$3"; exit 1; }
exec /bin/cp "$@"
EOF
    chmod 755 "$fake_bin/cp"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>"$case_root/err"; then
        fail "a rollback without its companion files was reported as success"
    fi
    assert_contains "$case_root/err" "cannot restore the companion files"
    [ ! -e "$home/bin/tailcat" ] || fail "a failed companion copy left a partial directory"
}

test_unsafe_receipt_value_stops_rollback() {
    local case_root fixtures fake_bin home metadata field
    prepare_upgraded_home unsafe-receipt
    for field in source requested_version resolved_version; do
        sed "s/^$field=.*/$field=two words/" "$case_root/previous.before" >"$metadata/previous-receipt"
        cp "$metadata/previous-receipt" "$case_root/previous.edited"
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>"$case_root/err"; then
            fail "a rollback recorded an unsafe $field"
        fi
        assert_contains "$case_root/err" "unsafe receipt value: two words"
        cp "$case_root/previous.before" "$metadata/previous-receipt"
        assert_upgraded_home_unchanged "an unsafe $field"
    done
}

test_late_failure_keeps_the_activated_artifact() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home late-failure
    make_release "$fixtures" v3.0.0 release-v3
    cat >"$fake_bin/sync" <<'EOF'
#!/bin/sh
metadata="$LABBY_INSTALL_DIR/.labby-install"
[ -e "$metadata/activation-journal" ] || ! grep -q 'resolved_version=v3' "$metadata/receipt"
EOF
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 >"$case_root/out" 2>"$case_root/err"; then
        fail "a failed final flush was reported as success"
    fi
    [ "$("$home/bin/labby")" = release-v3 ] || fail "a failed final flush changed the activated binary"
    [ "$(find "$metadata/artifacts" -type f | wc -l | tr -d ' ')" = 3 ] || fail "a failed final flush removed a retained artifact"
}

test_exit_after_setup_keeps_another_installers_staging() {
    local case_root fixtures fake_bin home metadata digest
    prepare_upgraded_home setup-overlap
    cat >"$case_root/labby" <<'EOF'
#!/bin/sh
# Setup runs after the lock is released; another installer starts staging.
[ "$1" != setup ] || mkdir "$LABBY_INSTALL_DIR/.labby-install/activation-journal"
EOF
    chmod 755 "$case_root/labby"
    digest=$(shasum -a 256 "$case_root/labby" | awk '{print $1}')
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_NO_SETUP=0 LABBY_SETUP_ROLE=client \
        LABBY_INSTALL_LOCAL_BINARY="$case_root/labby" LABBY_INSTALL_LOCAL_SHA256="$digest" >"$case_root/out" 2>&1
    [ -d "$metadata/activation-journal" ] || fail "the installer removed files staged by another installer"
}

test_directory_named_labby_is_refused() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home directory
    rm "$home/bin/labby"; mkdir "$home/bin/labby"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 >"$case_root/out" 2>"$case_root/err"; then
        fail "an installation into a directory named labby was reported as success"
    fi
    assert_contains "$case_root/err" "is a directory"
    [ -z "$(ls -A "$home/bin/labby")" ] || fail "the installer wrote into the directory named labby"
}

# Install v1.0.0 and v2.0.0, and set the variables the failure cases share.
prepare_upgraded_home() {
    case_root="$test_root/$1" fixtures="$test_root/$1/fixtures"
    fake_bin="$test_root/$1/fake-bin" home="$test_root/$1/home"
    metadata="$home/bin/.labby-install"
    mkdir -p "$fixtures" "$home"
    make_release "$fixtures" v1.0.0 release-v1
    make_release "$fixtures" v2.0.0 release-v2
    make_fake_tools "$fake_bin" "$fixtures"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>&1
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 >"$case_root/out" 2>&1
    cp "$metadata/receipt" "$case_root/receipt.before"
    cp "$metadata/previous-receipt" "$case_root/previous.before"
}

assert_upgraded_home_unchanged() {
    [ "$("$home/bin/labby")" = release-v2 ] || fail "$1 changed the installed binary"
    cmp "$case_root/receipt.before" "$metadata/receipt" || fail "$1 changed the receipt"
    cmp "$case_root/previous.before" "$metadata/previous-receipt" || fail "$1 changed the previous receipt"
    [ "$(find "$metadata/artifacts" -type f | wc -l | tr -d ' ')" = 2 ] || fail "$1 changed the retained artifacts"
    [ ! -e "$metadata/activation-journal" ] || fail "$1 left staged files behind"
    [ ! -e "$metadata/transaction-lock" ] || fail "$1 left the transaction lock behind"
}

test_failed_write_stops_before_activation() {
    local case_root fixtures fake_bin home metadata tool step
    prepare_upgraded_home failed-write
    make_release "$fixtures" v3.0.0 release-v3
    # Like a full disk: leave a partial destination and report the error.
    for tool in tar install cp; do
        cat >"$fake_bin/$tool" <<'EOF'
#!/bin/sh
destination=
for argument do destination=$argument; done
[ "${0##*/}" != tar ] || destination="$destination/labby"
case "$destination" in
    $LABBY_TEST_FAIL_WRITE) printf partial >"$destination"; echo "${0##*/}: No space left on device" >&2; exit 1 ;;
esac
exec "/usr/bin/${0##*/}" "$@"
EOF
        [ -x "/usr/bin/$tool" ] || sed -i.bak "s#/usr/bin/#/bin/#" "$fake_bin/$tool"
        chmod 755 "$fake_bin/$tool"
    done
    for step in '*/labby' '*/artifacts/*' '*/new-binary' '*/new-previous' '*/old-binary' '*/old-receipt' '*/old-previous' '*/old-channel'; do
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 \
            LABBY_TEST_FAIL_WRITE="$step" >"$case_root/out" 2>"$case_root/err"; then
            fail "a failed write to $step was reported as success"
        fi
        assert_contains "$case_root/err" "No space left on device"
        assert_contains "$case_root/err" "install.sh: cannot"
        assert_upgraded_home_unchanged "a failed write to $step"
    done
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>&1
    [ "$("$home/bin/labby")" = release-v1 ] || fail "rollback was lost after failed writes"
}

test_failed_recovery_copy_keeps_a_complete_binary() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home failed-recovery
    make_release "$fixtures" v3.0.0 release-v3
    cat >"$fake_bin/mv" <<'EOF'
#!/bin/sh
destination=
for argument do destination=$argument; done
case "$destination" in */.labby-update-channel) exit 9 ;; esac
exec /bin/mv "$@"
EOF
    cat >"$fake_bin/install" <<'EOF'
#!/bin/sh
destination=
for argument do destination=$argument; done
case "$3" in */old-binary) printf partial >"$destination"; exit 1 ;; esac
exec /usr/bin/install "$@"
EOF
    printf '#!/bin/sh\nexit 1\n' >"$fake_bin/ln"
    chmod 755 "$fake_bin/mv" "$fake_bin/install" "$fake_bin/ln"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 >"$case_root/out" 2>"$case_root/err"; then
        fail "failed activation and recovery reported success"
    fi
    assert_contains "$case_root/err" "activation recovery FAILED"
    [ "$("$home/bin/labby")" = release-v3 ] || fail "failed recovery left a partial binary"
    [ ! -e "$metadata/activation-journal/restore" ] || fail "failed recovery kept its partial copy"
    # On a full disk no copy succeeds, and recovery links the backups instead.
    rm "$fake_bin/mv" "$fake_bin/ln"
    printf '#!/bin/sh\nexit 1\n' >"$fake_bin/install"
    printf partial >"$metadata/activation-journal/restore"
    chmod 600 "$metadata/activation-journal/old-binary"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 >"$case_root/out" 2>&1
    [ "$("$home/bin/labby")" = release-v2 ] || fail "later recovery did not restore the prior binary"
    [ "$(file_mode "$home/bin/labby")" = 755 ] || fail "later recovery did not restore the binary mode"
    cmp "$case_root/receipt.before" "$metadata/receipt" || fail "later recovery did not restore the receipt"
}

test_binary_that_cannot_run_is_never_activated() {
    local case_root fixtures fake_bin home metadata digest status=0
    prepare_upgraded_home unrunnable
    make_release "$fixtures" v3.0.0 '' $'#!/nonexistent/loader\n'
    make_release "$fixtures" v4.0.0 '' $'#!/bin/sh\necho "labby 3.9.9"\n'
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 >"$case_root/out" 2>"$case_root/err" || status=$?
    [ "$status" = 3 ] || fail "installing a binary that cannot start exited $status"
    assert_contains "$case_root/err" "does not run on this system"
    assert_contains "$case_root/err" "glibc 2.39"
    assert_upgraded_home_unchanged "a binary that cannot start"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v4.0.0 >"$case_root/out" 2>"$case_root/err"; then
        fail "a binary reporting another version was installed"
    fi
    assert_contains "$case_root/err" "reports 'labby 3.9.9'"
    assert_upgraded_home_unchanged "a binary reporting another version"

    printf '#!/nonexistent/loader\n' >"$case_root/local"
    digest=$(shasum -a 256 "$case_root/local" | awk '{print $1}')
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 \
        LABBY_INSTALL_LOCAL_BINARY="$case_root/local" LABBY_INSTALL_LOCAL_SHA256="$digest" >"$case_root/out" 2>"$case_root/err"; then
        fail "a local binary that cannot start was installed"
    fi
    assert_upgraded_home_unchanged "a local binary that cannot start"
}

test_rollback_to_a_binary_that_cannot_run_is_refused() {
    local case_root fixtures fake_bin home metadata prior digest status=0
    prepare_upgraded_home unrunnable-rollback
    prior=$(sed -n 's/^artifact_sha256=//p' "$metadata/previous-receipt")
    printf '#!/nonexistent/loader\n' >"$metadata/artifacts/$prior/labby"
    digest=$(shasum -a 256 "$metadata/artifacts/$prior/labby" | awk '{print $1}')
    sed "s/^sha256=.*/sha256=$digest/" "$metadata/previous-receipt" >"$case_root/previous.before"
    cp "$case_root/previous.before" "$metadata/previous-receipt"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>"$case_root/err" || status=$?
    [ "$status" = 3 ] || fail "a rollback to a binary that cannot start exited $status"
    assert_contains "$case_root/err" "labby v1.0.0 does not run on this system"
    assert_upgraded_home_unchanged "a rollback to a binary that cannot start"
}

test_source_fallback_replaces_a_release_binary_that_cannot_run() {
    local case_root fixtures fake_bin home metadata status=0
    prepare_upgraded_home unrunnable-fallback
    make_release "$fixtures" v3.0.0 '' $'#!/nonexistent/loader\n'
    make_release "$fixtures" v4.0.0 '' $'#!/bin/sh\necho "labby 3.9.9"\n'
    cat >"$fake_bin/cargo" <<'EOF'
#!/bin/sh
while [ "$1" != --root ]; do shift; done
mkdir -p "$2/bin"; printf '%s' "$LABBY_TEST_PROGRAM" >"$2/bin/labby"
EOF
    chmod 755 "$fake_bin/cargo"
    # Only a binary that cannot run may be replaced, not one of another version.
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v4.0.0 LABBY_ALLOW_SOURCE_FALLBACK=1 \
        LABBY_TEST_PROGRAM=$'#!/bin/sh\necho built\n' >"$case_root/out" 2>"$case_root/err"; then
        fail "a source build replaced a release binary reporting another version"
    fi
    assert_upgraded_home_unchanged "a release binary reporting another version"
    # The result of the source build is checked too.
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 LABBY_ALLOW_SOURCE_FALLBACK=1 \
        LABBY_TEST_PROGRAM=$'#!/nonexistent/loader\n' >"$case_root/out" 2>"$case_root/err" || status=$?
    [ "$status" = 3 ] || fail "a source build that cannot start exited $status"
    assert_upgraded_home_unchanged "a source build that cannot start"
    make_failing_tools "$fake_bin"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 LABBY_ALLOW_SOURCE_FALLBACK=1 \
        LABBY_TEST_PROGRAM=$'#!/bin/sh\necho built\n' LABBY_TEST_FAIL_STATE=binary-activated \
        >"$case_root/out" 2>"$case_root/err"; then
        fail "a source build that could not be activated was reported as success"
    fi
    assert_contains "$case_root/err" "install.sh: could not activate the source build"
    [ "$("$home/bin/labby")" = release-v2 ] || fail "a source build that could not be activated replaced the binary"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 LABBY_ALLOW_SOURCE_FALLBACK=1 \
        LABBY_TEST_PROGRAM=$'#!/bin/sh\necho built\n' >"$case_root/out" 2>"$case_root/err" ||
        fail "the source fallback did not follow a release binary that cannot start"
    [ "$("$home/bin/labby")" = built ] || fail "the source build was not installed"
    assert_contains "$metadata/receipt" "source=source"
    [ "$(find "$metadata/artifacts" -type f | wc -l | tr -d ' ')" = 2 ] || fail "the binary that cannot start was retained"
}

test_temporary_directory_path_may_contain_spaces() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home temp-spaces
    mkdir -p "$case_root/My" "$case_root/My Files/tmp"
    printf keep >"$case_root/My/document"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        TMPDIR="$case_root/My Files/tmp" >"$case_root/out" 2>&1
    [ -f "$case_root/My/document" ] || fail "cleanup removed a directory the installer does not own"
    [ -z "$(ls -A "$case_root/My Files/tmp")" ] || fail "cleanup left temporary files behind"
}

expect_rollback_refused() {
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>"$case_root/err"; then
        fail "rollback without an older version was reported as a restore"
    fi
    assert_contains "$case_root/err" "$1"
}

expect_no_missing_file_errors() {
    ! grep "No such file" "$case_root/out" >&2 || fail "$1 read a file that does not exist"
}

expect_rollback_to_v1() {
    cmp "$case_root/previous.before" "$metadata/previous-receipt" || fail "$1 replaced the rollback receipt"
    [ "$(find "$metadata/artifacts" -type f | wc -l | tr -d ' ')" = 2 ] || fail "$1 removed the rollback artifact"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>&1
    [ "$("$home/bin/labby")" = release-v1 ] || fail "rollback after $1 did not restore the prior version"
    assert_contains "$metadata/receipt" "resolved_version=v1.0.0"
}

test_reinstalling_the_active_version_keeps_the_rollback_version() {
    local case_root fixtures fake_bin home metadata digest
    prepare_upgraded_home reinstall
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 >"$case_root/out" 2>&1
    cmp "$case_root/previous.before" "$metadata/previous-receipt" || fail "reinstall replaced the rollback receipt"
    # The same bytes from another source are the same version as well.
    cp "$home/bin/labby" "$case_root/local"
    digest=$(shasum -a 256 "$case_root/local" | awk '{print $1}')
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 \
        LABBY_INSTALL_LOCAL_BINARY="$case_root/local" LABBY_INSTALL_LOCAL_SHA256="$digest" >"$case_root/out" 2>&1
    expect_rollback_to_v1 "a reinstall"
}

test_receipt_without_a_stored_artifact_keeps_the_rollback_version() {
    local case_root fixtures fake_bin home metadata version
    for version in v2.0.0 v3.0.0; do
        prepare_upgraded_home "empty-receipt-$version"
        make_release "$fixtures" v3.0.0 release-v3
        : >"$metadata/receipt"
        run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION="$version" >"$case_root/out" 2>&1
        expect_rollback_to_v1 "installing $version over an empty receipt"
    done
    prepare_upgraded_home missing-artifact
    make_release "$fixtures" v3.0.0 release-v3
    rm -rf "$metadata/artifacts/$(sed -n 's/^artifact_sha256=//p' "$metadata/receipt")"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v3.0.0 >"$case_root/out" 2>&1
    expect_rollback_to_v1 "an upgrade from a version without its artifact"
}

test_rollback_never_reports_the_active_version_as_restored() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home rollback-target
    # Older installers could retain the active version as its own rollback.
    cp "$metadata/receipt" "$metadata/previous-receipt"
    expect_rollback_refused "the only version kept for rollback, v2.0.0, is already installed"
    [ "$("$home/bin/labby")" = release-v2 ] || fail "a refused rollback changed the installed binary"
    cmp "$case_root/receipt.before" "$metadata/receipt" || fail "a refused rollback changed the receipt"
    # A changed or missing binary is repaired from the stored artifact.
    printf '#!/bin/sh\necho changed\n' >"$home/bin/labby"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>&1
    [ "$("$home/bin/labby")" = release-v2 ] || fail "rollback did not repair a changed binary"
    rm "$home/bin/labby"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>&1
    [ "$("$home/bin/labby")" = release-v2 ] || fail "rollback did not repair a missing binary"
    expect_no_missing_file_errors "rollback without a binary"
    # So is a receipt that does not describe the installed binary.
    cp "$case_root/previous.before" "$metadata/receipt"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>&1
    assert_contains "$metadata/receipt" "resolved_version=v2.0.0"
    rm "$metadata/receipt"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 >"$case_root/out" 2>&1
    assert_contains "$metadata/receipt" "resolved_version=v2.0.0"
    expect_no_missing_file_errors "rollback without a receipt"

    # Installing one version twice leaves nothing to go back to.
    rm -rf "$home/bin"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>&1
    expect_no_missing_file_errors "a first install"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>&1
    expect_rollback_refused "no previous verified installation is available"
}

interrupt_installer() {
    # Run the installer in its own process group and send it signal $1 when it
    # reaches each of the named steps: download, cleanup, release.
    python3 - "${fixture_installer:-$repo_root/scripts/install.sh}" "$case_root" "$fake_bin" "$home" "$fixtures" "$@" <<'PYTHON'
import os, pathlib, signal, subprocess, sys, time
installer, root, tools, home, fixtures, name, *steps = sys.argv[1:]
number = getattr(signal, "SIG" + name)
env = {"HOME": home, "PATH": f"{tools}:/usr/bin:/bin:/usr/sbin:/sbin", "TMPDIR": root + "/tmp",
       "LABBY_TEST_FIXTURES": fixtures, "LABBY_INSTALL_DIR": home + "/bin", "LABBY_INSTALL_REPO": "example/labby",
       "LABBY_INSTALL_NO_SETUP": "1", "LABBY_INSTALL_VERSION": "v1.0.0", "LABBY_TEST_STEPS": root + "/steps"}
process = subprocess.Popen(["/bin/sh", installer], env=env, start_new_session=True, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, preexec_fn=lambda: signal.signal(number, signal.SIG_DFL))
for step in steps:
    deadline = time.monotonic() + 20
    while not pathlib.Path(root, "steps", step).exists():
        assert time.monotonic() < deadline, f"{name}: the installer never reached {step}"
        time.sleep(0.02)
    os.killpg(process.pid, number)
assert process.wait(timeout=20) == -number, f"{name}: installer ended with {process.returncode}"
PYTHON
}

test_abandoned_transaction_lock_is_reclaimed() {
    local case_root fixtures fake_bin home metadata lock round admitted pids
    prepare_upgraded_home abandoned-lock
    lock="$metadata/transaction-lock"
    mkdir "$lock"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 >"$case_root/out" 2>"$case_root/err"; then
        fail "installer reclaimed a new lock without an owner"
    fi
    assert_contains "$case_root/err" "remove $lock and retry"
    touch -t 202001010000 "$lock"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>&1 ||
        fail "installer did not reclaim an old lock without an owner"
    [ ! -e "$lock" ] || fail "reclaimed lock was not released"
    # Anything but a number names no owner.
    mkdir "$lock"; printf '%s\n' -1 >"$lock/pid"; touch -t 202001010000 "$lock"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 >"$case_root/out" 2>&1 ||
        fail "installer did not reclaim an old lock without a readable owner"
    # An installer that was killed during a takeover left its guard behind.
    mkdir "$lock" "$lock.takeover"; touch -t 202001010000 "$lock" "$lock.takeover"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 >"$case_root/out" 2>&1 ||
        fail "installer did not reclaim an old lock and an old takeover guard"
    mkdir "$lock"; printf '%s\n' "$$" >"$lock/pid"; touch -t 202001010000 "$lock"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 >"$case_root/out" 2>"$case_root/err"; then
        fail "installer reclaimed a lock with a live owner"
    fi
    assert_contains "$case_root/err" "running (pid $$)"
    assert_contains "$case_root/err" "remove $lock and retry"
    [ "$(cat "$lock/pid")" = "$$" ] || fail "refused installer changed another owner's lock"
    printf '%s\n' 99999999 >"$lock/pid"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 >"$case_root/out" 2>&1 ||
        fail "installer did not reclaim the lock of a dead owner"
    # kill may not signal this process, but it is alive.
    mkdir "$lock"; printf '1\n' >"$lock/pid"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 >"$case_root/out" 2>"$case_root/err"; then
        fail "installer reclaimed a lock with a live owner of another user"
    fi
    assert_contains "$case_root/err" "running (pid 1)"
    rm -rf "$lock"
    # Installers that find the same abandoned lock admit one at a time.
    mkdir "$lock"; touch -t 202001010000 "$lock"
    for round in 1 2 3 4; do
        run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 \
            LABBY_TEST_SYNC_HOLD="$case_root/hold" >"$case_root/out.$round" 2>"$case_root/err.$round" &
        pids[round]=$!
    done
    for _ in $(seq 1 200); do
        [ "$(grep -l 'another Labby installation' "$case_root"/err.? | wc -l | tr -d ' ')" = 3 ] && break
        sleep 0.05
    done
    : >"$case_root/hold.release"
    admitted=0
    for round in 1 2 3 4; do if wait "${pids[round]}"; then admitted=$((admitted + 1)); fi; done
    [ "$admitted" = 1 ] || fail "$admitted installers entered the transaction of one abandoned lock"
    [ -z "$(find "$metadata" -name 'transaction-lock*')" ] || fail "lock takeover left files behind"
    printf 'not a directory' >"$lock"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>"$case_root/err"; then
        fail "installer ran without a transaction lock"
    fi
    assert_contains "$case_root/err" "cannot create the installer lock"
}

test_lock_takeover_never_removes_a_new_lock() {
    local case_root fixtures fake_bin home metadata lock moment
    prepare_upgraded_home lock-takeover
    lock="$metadata/transaction-lock"
    # Another installer gets the lock right after the guard was taken, or right
    # after the abandoned lock was moved away.
    cat >"$fake_bin/mkdir" <<'EOF'
#!/bin/sh
/bin/mkdir "$@" || exit
case "$LABBY_TEST_MOMENT:$1" in guarded:*.takeover) lock=${1%.takeover}; echo 1 >"$lock/pid" ;; esac
EOF
    cat >"$fake_bin/rm" <<'EOF'
#!/bin/sh
/bin/rm "$@"
case "$LABBY_TEST_MOMENT:$2" in moved:*.stale.*) lock=${2%.stale.*}; /bin/mkdir "$lock"; echo 1 >"$lock/pid" ;; esac
EOF
    chmod 755 "$fake_bin/mkdir" "$fake_bin/rm"
    for moment in guarded moved; do
        mkdir "$lock"; printf '%s\n' 99999999 >"$lock/pid"
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 LABBY_TEST_MOMENT="$moment" \
            >"$case_root/out" 2>"$case_root/err"; then
            fail "installer took a lock that another installer got first ($moment)"
        fi
        assert_contains "$case_root/err" "another Labby installation is starting"
        [ "$(cat "$lock/pid")" = 1 ] || fail "lock takeover removed another installer's lock ($moment)"
        [ ! -e "$lock.takeover" ] || fail "refused takeover kept its guard ($moment)"
        rm -rf "$lock"
    done
}

test_lock_with_a_reused_pid_is_reclaimed() {
    local case_root fixtures fake_bin home metadata lock started
    prepare_upgraded_home reused-pid
    lock="$metadata/transaction-lock"
    # The owner started at another time than the live process with its pid.
    mkdir "$lock"; printf '%s\n' "$$" >"$lock/pid"; printf '%s 1\n' "$$" >"$lock/started"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 >"$case_root/out" 2>&1 ||
        fail "installer did not reclaim the lock of a reused pid"
    # Without a usable start time a live pid stays the owner.
    for started in "$$ " '1 1'; do
        mkdir "$lock"; printf '%s\n' "$$" >"$lock/pid"; printf '%s\n' "$started" >"$lock/started"
        if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 >"$case_root/out" 2>"$case_root/err"; then
            fail "installer reclaimed a live owner's lock with the start time '$started'"
        fi
        assert_contains "$case_root/err" "running (pid $$)"
        rm -rf "$lock"
    done
    # In a container an installer often gets the pid of the one before it.
    printf '#!/bin/sh\nmkdir "%s"; echo $$ >"%s/pid"\nexec /bin/sh "%s"\n' \
        "$lock" "$lock" "$repo_root/scripts/install.sh" >"$case_root/same-pid"
    fixture_installer="$case_root/same-pid" \
        run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 >"$case_root/out" 2>&1 ||
        fail "installer did not reclaim a lock with its own pid"
    [ ! -e "$lock" ] || fail "reclaimed lock was not released"
    # Not while another installer is taking that lock over.
    mkdir "$lock.takeover"
    if fixture_installer="$case_root/same-pid" \
        run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 >"$case_root/out" 2>"$case_root/err"; then
        fail "two installers took over the same lock"
    fi
    assert_contains "$case_root/err" "another Labby installation is starting"
    [ -e "$lock/pid" ] || fail "refused installer removed a lock that it did not hold"
    rm -rf "$lock" "$lock.takeover"
    # macOS has no /proc. There ps tells when a process started.
    sed 's|/proc/|/no-proc/|g' "$repo_root/scripts/install.sh" >"$case_root/no-proc"
    mkdir "$lock"; printf '%s\n' "$$" >"$lock/pid"; printf '%s 1\n' "$$" >"$lock/started"
    fixture_installer="$case_root/no-proc" \
        run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 >"$case_root/out" 2>&1 ||
        fail "installer without /proc did not reclaim the lock of a reused pid"
    printf '#!/bin/sh\nexit 1\n' >"$fake_bin/ps"; chmod 755 "$fake_bin/ps"
    mkdir "$lock"; printf '%s\n' "$$" >"$lock/pid"; printf '%s 1\n' "$$" >"$lock/started"
    if fixture_installer="$case_root/no-proc" \
        run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_RECOVER_ONLY=1 >"$case_root/out" 2>"$case_root/err"; then
        fail "installer reclaimed a live owner's lock without knowing its start time"
    fi
    assert_contains "$case_root/err" "running (pid $$)"
}

prepare_interrupted_home() {
    prepare_upgraded_home "$1"
    mv "$fake_bin/curl" "$fake_bin/curl-fixture"
    cat >"$fake_bin/curl" <<'EOF'
#!/bin/sh
"${0%/*}/curl-fixture" "$@" || exit
case "$*" in *.tar.gz) : >"$LABBY_TEST_STEPS/download"; sleep 1 ;; esac
EOF
    cat >"$fake_bin/rm" <<'EOF'
#!/bin/sh
case "$*" in
    *"$TMPDIR"/*) echo started >>"$LABBY_TEST_STEPS/cleanup"; sleep 0.2 ;;
    *transaction-lock)
        if [ -e "$LABBY_TEST_STEPS/next-installer" ]; then
            /bin/rm "$LABBY_TEST_STEPS/next-installer"
            /bin/rm "$@"
            mkdir "$2" "${2%/*}/activation-journal"
            echo 1 >"$2/pid"
            : >"$LABBY_TEST_STEPS/release"; sleep 0.2
            exit
        fi
        # An interrupted removal may already have deleted the owner.
        /bin/rm "$2/pid"
        : >"$LABBY_TEST_STEPS/release"; sleep 0.2 ;;
esac
exec /bin/rm "$@"
EOF
    chmod 755 "$fake_bin/curl" "$fake_bin/rm"
    mkdir "$case_root/tmp" "$case_root/steps"
}

test_inherited_verifier_is_ignored() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home inherited-verifier
    cp "$fake_bin/gh" "$case_root/accept-everything"
    printf '#!/bin/sh\ncase "$*" in --version) echo "gh version 2.102.0" ;; "attestation verify --help"|"auth status"*) ;; *) exit 1 ;; esac\n' >"$fake_bin/gh"
    if run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        GH_VERIFIER="$case_root/accept-everything" >"$case_root/out" 2>"$case_root/err"; then
        fail "an inherited variable selected the provenance verifier"
    fi
    assert_contains "$case_root/err" "provenance verification FAILED"
    assert_upgraded_home_unchanged "a rejected provenance check"
}

test_install_names_the_labby_that_wins_on_path() {
    local case_root fixtures fake_bin home metadata
    prepare_upgraded_home path-note
    assert_contains "$case_root/out" "$home/bin is not on your PATH"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v1.0.0 \
        PATH="$fake_bin:$home/bin:/usr/bin:/bin" >"$case_root/out" 2>&1
    if grep -Fq NOTE: "$case_root/out"; then fail "installer warned although its binary wins on PATH"; fi
    printf '#!/bin/sh\necho "labby 0.0.1"\n' >"$fake_bin/labby"; chmod 755 "$fake_bin/labby"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_VERSION=v2.0.0 \
        PATH="$fake_bin:$home/bin:/usr/bin:/bin" >"$case_root/out" 2>&1
    assert_contains "$case_root/out" "running labby starts $fake_bin/labby, not $home/bin/labby"
    ln -sf "$home/bin/labby" "$fake_bin/labby"
    run_installer "$home" "$fixtures" "$fake_bin" LABBY_INSTALL_ROLLBACK=1 \
        PATH="$fake_bin:$home/bin:/usr/bin:/bin" >"$case_root/out" 2>&1
    if grep -Fq NOTE: "$case_root/out"; then fail "installer warned about a link to its own binary"; fi
}

test_interrupted_download_leaves_no_files() {
    local case_root fixtures fake_bin home metadata signal
    prepare_interrupted_home interrupted-download
    for signal in HUP INT PIPE TERM; do
        rm -f "$case_root/steps"/*
        # The second signal arrives while the first one is still cleaning up.
        interrupt_installer "$signal" download cleanup
        [ "$(cat "$case_root/steps/cleanup")" = started ] || fail "a second $signal interrupted the cleanup"
        [ -z "$(ls -A "$case_root/tmp")" ] || fail "$signal left downloaded files behind"
        assert_upgraded_home_unchanged "$signal"
    done
}

test_interrupted_lock_creation_leaves_no_lock() {
    local case_root fixtures fake_bin home metadata signal step
    prepare_interrupted_home interrupted-creation
    cat >"$fake_bin/mkdir" <<'EOF'
#!/bin/sh
/bin/mkdir "$@" || exit
case "$1" in *transaction-lock*) : >"$LABBY_TEST_STEPS/${1##*/}"; sleep 0.2 ;; esac
EOF
    chmod 755 "$fake_bin/mkdir"
    for signal in HUP INT PIPE TERM; do
        for step in transaction-lock transaction-lock.takeover; do
            rm -f "$case_root/steps"/*
            # Only an abandoned lock needs a takeover.
            if [ "$step" != transaction-lock ]; then
                mkdir "$metadata/transaction-lock"; touch -t 202001010000 "$metadata/transaction-lock"
            fi
            interrupt_installer "$signal" "$step"
            [ -z "$(find "$metadata" -name 'transaction-lock*')" ] || fail "$signal during $step left a lock behind"
            [ ! -e "$case_root/steps/download" ] || fail "$signal during $step did not stop the installation"
            assert_upgraded_home_unchanged "$signal during $step"
        done
    done
}

test_interrupted_lock_release_leaves_no_lock() {
    local case_root fixtures fake_bin home metadata
    prepare_interrupted_home interrupted-release
    interrupt_installer TERM release
    [ "$("$home/bin/labby")" = release-v1 ] || fail "an interrupted lock release undid the installation"
    [ -z "$(ls -A "$case_root/tmp")" ] || fail "an interrupted lock release left temporary files behind"
    [ ! -e "$metadata/transaction-lock" ] || fail "an interrupted lock release left the lock behind"

    # Another installer may take the lock the moment it is gone.
    : >"$case_root/steps/next-installer"
    rm -f "$case_root/steps/release"
    interrupt_installer TERM release
    [ -d "$metadata/activation-journal" ] || fail "an interrupted lock release removed another installer's staging"
    [ "$(cat "$metadata/transaction-lock/pid")" = 1 ] || fail "an interrupted lock release removed another installer's lock"
}

# Run one test by name while working on it.
if [ -n "${LABBY_TEST_FUNCTION:-}" ]; then
    case "$LABBY_TEST_FUNCTION" in test_*) "$LABBY_TEST_FUNCTION" ;; *) fail "unknown test: $LABBY_TEST_FUNCTION" ;; esac
    exit
fi

test_first_run_setup_forwards_options_and_propagates_failure
test_failed_journal_retirement_preserves_backups
test_recovery_copies_where_links_are_unsupported
test_every_staging_step_stops_before_activation
test_failed_activation_state_restores_the_prior_installation
test_unreadable_receipt_never_prunes_artifacts
test_incomplete_release_list_is_not_used
test_failed_source_build_keeps_the_installed_binary
test_failed_companion_copy_leaves_no_partial_directory
test_unsafe_receipt_value_stops_rollback
test_late_failure_keeps_the_activated_artifact
test_exit_after_setup_keeps_another_installers_staging
test_directory_named_labby_is_refused
test_failed_write_stops_before_activation
test_failed_recovery_copy_keeps_a_complete_binary
test_binary_that_cannot_run_is_never_activated
test_rollback_to_a_binary_that_cannot_run_is_refused
test_source_fallback_replaces_a_release_binary_that_cannot_run
test_temporary_directory_path_may_contain_spaces
test_reinstalling_the_active_version_keeps_the_rollback_version
test_receipt_without_a_stored_artifact_keeps_the_rollback_version
test_rollback_never_reports_the_active_version_as_restored
test_abandoned_transaction_lock_is_reclaimed
test_lock_takeover_never_removes_a_new_lock
test_lock_with_a_reused_pid_is_reclaimed
test_interrupted_download_leaves_no_files
test_interrupted_lock_creation_leaves_no_lock
test_inherited_verifier_is_ignored
test_install_names_the_labby_that_wins_on_path
test_interrupted_lock_release_leaves_no_lock

test_installers_share_a_process_level_transaction_lock
test_artifact_retention_keeps_only_current_and_rollback
test_install_removes_only_retired_tailcat_companions
test_durability_barrier_failure_prevents_activation
test_launchd_integrates_updates_after_health_check
test_macos_updates_without_gh_use_the_recorded_environment
test_root_installer_is_self_contained_when_piped_from_arbitrary_cwd
test_pinned_verifier_bootstrap_handles_missing_old_and_corrupt_bytes
test_release_install_fails_before_download_without_gh
test_release_install_fails_before_download_without_gh_attestation_support
test_legacy_release_requires_auth_before_archive_download
test_bundle_transport_failures_never_select_legacy_auth
test_macos_legacy_404_still_requires_attestation
test_a_release_that_does_not_exist_is_named_as_the_cause
test_a_release_for_another_system_is_downloaded_and_not_installed
test_public_bundle_verification_needs_no_account
test_latest_api_failure_never_uses_mutable_latest_download
test_release_failure_matrix_preserves_existing_binary
test_checksum_ignores_sidecar_subject_and_hashes_requested_archive
test_cached_artifact_is_rehashed_before_reuse
test_local_candidate_requires_and_records_exact_digest
test_local_candidate_stages_once_before_verification
test_activation_failure_restores_binary_and_both_receipts
test_crash_recovery_restores_every_activation_boundary
test_interrupted_journal_cleanup_preserves_committed_files
test_recovery_failure_is_reported_and_journal_is_retained
test_unprepared_journal_never_changes_live_installation
test_launchd_uses_stable_labby_home_not_installer_working_directory
test_launchd_rejects_relative_binary_and_state_paths
test_launchd_full_lifecycle_and_repeated_install
test_launchd_restart_checks_the_installed_address
test_launchd_health_must_come_from_the_service
test_launchd_health_wait_outlasts_a_stopping_process
test_launchd_health_wait_is_bounded
test_launchd_health_url_reaches_the_bind_host
test_launchd_plist_escapes_all_configured_xml_values
test_launchd_propagates_launchctl_failures
test_checksum_mismatch_fails_closed_and_preserves_prior_binary
test_latest_selects_newest_release_with_platform_asset
test_release_channels
test_expected_installation_guard
test_anonymous_discovery_fails_closed_and_ignores_tokens
test_pinned_jq_bootstrap_and_checksum
test_release_discovery_timeout
test_release_discovery_cancellation
test_receipt_and_offline_rollback_restore_exact_prior_binary
test_pinned_source_fallback_preserves_requested_tag
test_latest_source_fallback_records_and_builds_resolved_revision
echo "installer behavioral tests passed"
