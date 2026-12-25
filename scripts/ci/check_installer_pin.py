#!/usr/bin/env python3
"""Check the installer commit that the README install command pins.

The README cannot pin the commit that contains it, so the pin may be one
installer revision behind, never two. Whatever it pins must install the newest
stable release, not a newer prerelease.
"""
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

INSTALLER = 'scripts/install.sh'
READMES = ('README.md', 'packages/labby-mcp/README.md')
PIN = re.compile(r'raw\.githubusercontent\.com/dinglebear-ai/labby/([^/\s]+)/' + re.escape(INSTALLER))
CATALOG = """[
{"tag_name":"v2.0.0-dev.1","draft":false,"prerelease":true,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]},
{"tag_name":"v1.0.0","draft":false,"prerelease":false,"assets":[{"name":"lab-x86_64-unknown-linux-gnu.tar.gz"}]}]
"""
# Serve only the release catalog; every download fails, so nothing is installed.
CURL = """#!/bin/sh
out=/dev/stdout; status=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) out=$2; shift 2 ;;
    -w) status=200; shift 2 ;;
    https://api.github.com/*/releases[?]*) url=$1; shift ;;
    *) shift ;;
  esac
done
[ -n "${url:-}" ] || exit 22
cat "${0%/*}/catalog.json" >"$out"
printf '%s' "$status"
"""
GH = """#!/bin/sh
case "$*" in --version) echo 'gh version 2.102.0' ;; 'attestation verify --help') ;; *) exit 1 ;; esac
"""
UNAME = """#!/bin/sh
case "${1:-}" in -m) echo x86_64 ;; *) echo Linux ;; esac
"""


def git(root, *args):
    result = subprocess.run(['git', *args], cwd=root, capture_output=True, text=True, timeout=60)
    return result.stdout if result.returncode == 0 else None


def pinned_commit(root):
    pins = {commit for name in READMES for commit in PIN.findall((root / name).read_text())}
    if len(pins) != 1 or not re.fullmatch(r'[0-9a-f]{40}', next(iter(pins))):
        raise ValueError(f'the READMEs must pin {INSTALLER} at one full commit SHA, found {sorted(pins)}')
    return pins.pop()


def selected_release(installer):
    """Run the installer against a fixture catalog and return the tag it resolves."""
    with tempfile.TemporaryDirectory(prefix='labby-installer-pin-') as temporary:
        work = Path(temporary)
        tools = work / 'tools'
        tools.mkdir()
        for name, body in (('curl', CURL), ('gh', GH), ('uname', UNAME), ('sync', '#!/bin/sh\n'),
                           ('catalog.json', CATALOG)):
            (tools / name).write_text(body)
            (tools / name).chmod(0o755)
        script = work / 'install.sh'
        script.write_text(installer)
        environment = {'PATH': f'{tools}{os.pathsep}{os.environ["PATH"]}', 'HOME': temporary, 'TMPDIR': temporary,
                       'LABBY_INSTALL_DIR': str(work / 'bin'), 'LABBY_INSTALL_NO_SETUP': '1'}
        result = subprocess.run(['sh', str(script)], env=environment, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=60)
        match = re.search(r'resolved latest binary release to (\S+)', result.stderr)
        return match[1] if match else None


def check(root, main='origin/main'):
    """Return a warning, or None when the README pins the current installer."""
    pin = pinned_commit(root)
    if git(root, 'merge-base', '--is-ancestor', pin, 'HEAD') is None:
        raise ValueError(f'pinned installer commit {pin} is not in the history of this checkout')
    pinned = git(root, 'show', f'{pin}:{INSTALLER}')
    if pinned is None:
        raise ValueError(f'commit {pin} has no {INSTALLER}')
    selected = selected_release(pinned)
    if selected != 'v1.0.0':
        raise ValueError(f'the installer at {pin} selects {selected or "no release"} instead of the newest stable release')
    current = (root / INSTALLER).read_text()
    if pinned == current:
        return None

    base = (git(root, 'merge-base', 'HEAD', main) or '').strip()
    if not base:
        raise ValueError(f'cannot find the merge base with {main}; fetch the full history')
    revisions = git(root, 'log', '--first-parent', '-2', '--format=%H', base, '--', INSTALLER).split()
    changed_here = git(root, 'show', f'{base}:{INSTALLER}') != current
    # This branch replaces the newest main revision; main itself is one ahead.
    allowed = revisions[0] if changed_here else revisions[-1]
    if git(root, 'show', f'{allowed}:{INSTALLER}') != pinned:
        raise ValueError(f'the pinned installer is more than one revision old; pin {revisions[0]} in README.md '
                         'and run packages/labby-mcp/scripts/sync-readme.js')
    return None if changed_here else f'README.md pins the previous installer; move the pin to {revisions[0]}'


if __name__ == '__main__':
    try:
        warning = check(Path.cwd())
    except ValueError as error:
        print(f'::error file=README.md::{error}')
        sys.exit(1)
    print(f'::warning file=README.md::{warning}' if warning else 'README.md installer pin is valid')
