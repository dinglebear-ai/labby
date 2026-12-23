#!/usr/bin/env python3
import os
import pathlib
import re
import stat
import sys
import unittest
import subprocess
import json
import shutil
import tempfile
import hashlib
import time

ROOT = pathlib.Path(os.environ.get("LABBY_TOPOLOGY_ROOT", pathlib.Path(__file__).parents[2]))


class IncusContract(unittest.TestCase):
    """Incus supply, image-definition, install-guidance, and rolling-pointer contracts."""

    def text(self, path):
        return (ROOT / path).read_text()

    def test_smoke_forwarding_preserves_existing_rules_and_cleans_only_owned_rules(self):
        source = self.text("scripts/ci/smoke-incus-image.sh")
        functions = source[source.index("ensure_smoke_forwarding() {"):source.index("default_storage_pool() {")]
        for mode, expected in (("absent", 0), ("existing", 0), ("new", 4), ("partial", 3), ("cleanup-failure", 4)):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                log = pathlib.Path(directory) / "calls"
                harness = """set -eu
GITHUB_ACTIONS=true
SMOKE_FORWARD_BRIDGE=''
SMOKE_FORWARD_COMMENT=labby-incus-smoke-fixture
SMOKE_FORWARD_OUTBOUND=0
SMOKE_FORWARD_RETURN=0
OWNED_OUTBOUND=0
OWNED_RETURN=0
have() { return 0; }
log() { :; }
die() { exit 1; }
incus_cmd() {
    if [[ "$1" == profile ]]; then
        printf 'incusbr0\n'
    elif [[ "$1 $2" == 'network list' ]]; then
        printf 'incusbr0,bridge,YES\n'
    else
        printf 'true\n'
    fi
}
sudo_cmd() {
    shift
    [[ "$1" == -w && "$2" == 5 ]] || return 99
    shift 2
    if [[ "$1" == -L ]]; then [[ "$MODE" != absent ]]; return; fi
    if [[ "$1" == -C ]]; then
        if [[ "$*" != *--comment* ]]; then [[ "$MODE" == existing ]]; return; fi
        if [[ "$3" == -i ]]; then [[ "$OWNED_OUTBOUND" == 1 ]]; else [[ "$OWNED_RETURN" == 1 ]]; fi
        return
    fi
    printf '%s\n' "$*" >> "$CALL_LOG"
    if [[ "$MODE" == partial && "$1" == -I && "$3" == -o ]]; then return 1; fi
    if [[ "$MODE" == cleanup-failure && "$1" == -D ]]; then return 1; fi
    if [[ "$1" == -I ]]; then
        if [[ "$3" == -i ]]; then OWNED_OUTBOUND=1; else OWNED_RETURN=1; fi
    else
        if [[ "$3" == -i ]]; then OWNED_OUTBOUND=0; else OWNED_RETURN=0; fi
    fi
}
""" + functions + """
if ensure_smoke_forwarding; then setup=0; else setup=$?; fi
if cleanup_smoke_forwarding; then cleanup=0; else cleanup=$?; fi
printf '%s %s\n' "$setup" "$cleanup"
"""
                env = dict(os.environ, MODE=mode, CALL_LOG=str(log))
                result = subprocess.run(["bash", "-c", harness], env=env, text=True, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)
                calls = log.read_text().splitlines() if log.exists() else []
                self.assertEqual(len(calls), expected, calls)
                self.assertTrue(all("DOCKER-USER" in call and "incusbr0" in call and "--comment labby-incus-smoke-fixture" in call for call in calls))
                deletes = [call for call in calls if " -D " in " " + call + " "]
                self.assertEqual(len(deletes), 1 if mode == "partial" else 2 if mode in {"new", "cleanup-failure"} else 0)
                self.assertEqual(result.stdout.strip(), "1 0" if mode == "partial" else "0 1" if mode == "cleanup-failure" else "0 0")

    def test_bootstrap_copies_backups_when_private_parent_is_initially_absent(self):
        bootstrap = self.text("scripts/incus-bootstrap.sh")
        commands = [line.strip() for line in bootstrap.splitlines()
                    if line.strip().startswith('incus exec "$NAME" -- sh -c ')
                    and "cp -a /home/labby/.labby" in line]
        self.assertEqual(len(commands), 2, "exercise both owned-state and web-assets captures")
        for command in commands:
            with self.subTest(command=command), tempfile.TemporaryDirectory() as directory:
                root = pathlib.Path(directory)
                source = root / "source"
                (source / "web-assets").mkdir(parents=True)
                (source / ".env").write_text("private fixture\n")
                (source / ".env").chmod(0o600)
                (source / "web-assets/index.html").write_text("previous web assets\n")
                parent = root / "backup-parent"
                mapped = command.replace("/home/labby/.labby", str(source)).replace("/var/lib/labby", str(parent))
                harness = ("set -eu\nNAME=fixture\n"
                           + f"state_backup='{parent}/.bootstrap-state-fixture'\n"
                           + "quote() { printf \"'%s'\" \"$1\"; }\n"
                           + 'incus() { shift 3; "$@"; }\n' + mapped)
                result = subprocess.run(["sh", "-c", harness], capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(stat.S_IMODE(parent.stat().st_mode), 0o700)
                backups = list(parent.iterdir())
                self.assertEqual(len(backups), 1)
                if "bootstrap-web" in command:
                    self.assertEqual((backups[0] / "index.html").read_text(), "previous web assets\n")
                else:
                    self.assertEqual((backups[0] / ".env").read_text(), "private fixture\n")
                    self.assertEqual(stat.S_IMODE((backups[0] / ".env").stat().st_mode), 0o600)
                self.assertTrue((source / "web-assets/index.html").is_file())

    def run_smoke_firewall_fixture(self, *, ci="true", github_actions="", docker=True, borrowed=False,
                                   borrowed_comment=None, fail_first=False, fail_second=False, fail_cleanup=False, managed=True,
                                   bridge_type="bridge", nat=True, interrupt_after_insert=False, fail_probe=False):
        smoke = self.text("scripts/ci/smoke-incus-image.sh")
        definitions = smoke.split('if [[ -z "$image_tar" ]]; then', 1)[0]
        # Execute the real setup and EXIT cleanup against a stateful fake firewall.
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            state = root / "rules"
            calls = root / "calls"
            initial = ["-i fixturebr0 -j ACCEPT", "-o fixturebr0 -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT"] if borrowed else []
            if borrowed_comment:
                initial = [rule.replace(" -j ACCEPT", f" -m comment --comment {borrowed_comment} -j ACCEPT") for rule in initial]
            state.write_text("\n".join(initial) + ("\n" if initial else ""))
            firewall = root / "iptables"
            firewall.write_text("#!/usr/bin/env python3\n" +
                "import os,pathlib,sys,signal\n" +
                "p=pathlib.Path(os.environ['FAKE_RULES']); log=pathlib.Path(os.environ['FAKE_CALLS'])\n" +
                "args=sys.argv[1:]\n" +
                "if args[:2]!=['-w','5']: sys.exit(19)\n" +
                "args=args[2:]; log.open('a').write(' '.join(args)+'\\n')\n" +
                "rules=p.read_text().splitlines(); action=args[0]\n" +
                "if action=='-L': sys.exit(0 if os.environ['FAKE_DOCKER']=='1' else 1)\n" +
                "rule=' '.join(args[2:])\n" +
                "if action=='-C':\n" +
                " if os.environ['FAKE_FAIL_PROBE']=='1' and '--comment' in args: sys.exit(4)\n" +
                " sys.exit(0 if rule in rules else 1)\n" +
                "if action=='-I':\n" +
                " if os.environ['FAKE_FAIL_FIRST']=='1' and '-i' in args: sys.exit(8)\n" +
                " if os.environ['FAKE_FAIL_SECOND']=='1' and '-o' in args: sys.exit(9)\n" +
                " rules.append(rule)\n" +
                "elif action=='-D':\n" +
                " if os.environ['FAKE_FAIL_CLEANUP']=='1': sys.exit(10)\n" +
                " rules.remove(rule)\n" +
                "else: sys.exit(20)\n" +
                "p.write_text('\\n'.join(rules)+('\\n' if rules else ''))\n" +
                "if action=='-I' and os.environ['FAKE_INTERRUPT']=='1': os.kill(int(os.environ['FAKE_PARENT']), signal.SIGTERM)\n")
            firewall.chmod(0o755)
            harness = definitions + r"""
                sudo_cmd() { "$@"; }
                incus() { return 0; }
                incus_has_storage_pool() { return 0; }
                incus_cmd() {
                    if [[ "$*" == "profile device get default eth0 network" ]]; then
                        printf 'fixturebr0\n'
                    elif [[ "$*" == "network list --format csv" ]]; then
                        printf 'fixturebr0,%s,%s,10.0.0.1/24,none,fixture,0,CREATED\n' "$FAKE_BRIDGE_TYPE" "$FAKE_MANAGED"
                    elif [[ "$1 $2" == "network list" ]]; then
                        printf 'Error: unknown shorthand flag in network list\n' >&2
                        return 2
                    elif [[ "$*" == "network get fixturebr0 ipv4.nat" ]]; then
                        printf '%s\n' "$FAKE_NAT"
                    else
                        return 0
                    fi
                }
                SMOKE_FORWARD_COMMENT=labby-incus-smoke-fixture
                export FAKE_PARENT=$$
                ensure_incus_ready
                cp "$FAKE_RULES" "$FAKE_RULES.after_setup"
            """
            env = dict(os.environ, CI=ci, GITHUB_ACTIONS=github_actions,
                       PATH=str(root) + os.pathsep + os.environ["PATH"],
                       FAKE_RULES=str(state), FAKE_CALLS=str(calls),
                       FAKE_MANAGED="YES" if managed else "NO", FAKE_BRIDGE_TYPE=bridge_type,
                       FAKE_NAT="true" if nat else "false", FAKE_DOCKER="1" if docker else "0",
                       FAKE_FAIL_FIRST="1" if fail_first else "0", FAKE_FAIL_SECOND="1" if fail_second else "0",
                       FAKE_FAIL_CLEANUP="1" if fail_cleanup else "0",
                       FAKE_INTERRUPT="1" if interrupt_after_insert else "0",
                       FAKE_FAIL_PROBE="1" if fail_probe else "0")
            fixture_script = root / "fixture.sh"
            fixture_script.write_text(harness)
            result = subprocess.run(["bash", "--noprofile", "--norc", str(fixture_script)],
                                    env=env, capture_output=True, text=True, timeout=10)
            after_setup = pathlib.Path(str(state) + ".after_setup")
            return result, initial, (after_setup.read_text().splitlines() if after_setup.exists() else None), state.read_text().splitlines(), (calls.read_text().splitlines() if calls.exists() else [])

    def test_smoke_ci_docker_firewall_cleans_interrupted_insertion(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture(interrupt_after_insert=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIsNone(setup)
        self.assertEqual(final, initial)
        self.assertEqual(sum(line.startswith("-D ") for line in calls), 1)

    def test_smoke_ci_docker_firewall_failed_cleanup_probe_fails_script(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture(fail_probe=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(final, setup)
        self.assertFalse(any(line.startswith("-D ") for line in calls))
        self.assertIn("failed to remove owned smoke forwarding rules", result.stdout)

    def test_smoke_ci_docker_firewall_allows_bridge_egress_and_cleans_owned_rules(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(setup, ["-i fixturebr0 -m comment --comment labby-incus-smoke-fixture -j ACCEPT", "-o fixturebr0 -m conntrack --ctstate RELATED,ESTABLISHED -m comment --comment labby-incus-smoke-fixture -j ACCEPT"])
        self.assertEqual(final, initial)
        self.assertEqual(sum(line.startswith("-D ") for line in calls), 2)
        self.assertFalse(any("FORWARD" in line or "-P " in line for line in calls))

    def test_smoke_ci_docker_firewall_preserves_borrowed_rules(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture(borrowed=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(setup, initial)
        self.assertEqual(final, initial)
        self.assertTrue(any(line.startswith("-C ") for line in calls))
        self.assertFalse(any(line.startswith(("-D ", "-I ")) for line in calls))

    def test_smoke_ci_docker_firewall_cleanup_preserves_another_runs_tagged_rules(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture(
            borrowed=True, borrowed_comment="different-smoke-run")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(setup), 4)
        self.assertEqual(final, initial)
        deletes = [line for line in calls if line.startswith("-D ")]
        self.assertEqual(len(deletes), 2)
        self.assertTrue(all("--comment labby-incus-smoke-fixture" in line for line in deletes))
        self.assertFalse(any("--comment different-smoke-run" in line for line in deletes))

    def test_smoke_ci_docker_firewall_cleans_partial_setup_failure(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture(fail_second=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(final, initial)
        self.assertIn("-D DOCKER-USER -i fixturebr0 -m comment --comment labby-incus-smoke-fixture -j ACCEPT", calls)
        self.assertFalse(any(line.startswith("-D DOCKER-USER -o ") for line in calls))

    def test_smoke_ci_docker_firewall_rejects_unmanaged_interface(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture(managed=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(final, initial)
        self.assertFalse(any(line.startswith(("-I ", "-D ")) for line in calls))

    def test_smoke_ci_docker_firewall_rejects_non_bridge_and_non_nat_networks(self):
        for options in ({"bridge_type": "physical"}, {"nat": False}):
            with self.subTest(options=options):
                result, initial, setup, final, calls = self.run_smoke_firewall_fixture(**options)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(final, initial)
                self.assertFalse(any(line.startswith(("-I ", "-D ")) for line in calls))

    def test_smoke_ci_docker_firewall_first_insert_failure_owns_no_rules(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture(fail_first=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(final, initial)
        self.assertFalse(any(line.startswith("-D ") for line in calls))

    def test_smoke_ci_docker_firewall_cleanup_failure_fails_script(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture(fail_cleanup=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(final, setup)
        self.assertEqual(sum(line.startswith("-D ") for line in calls), 2)
        self.assertIn("failed to remove owned smoke forwarding rules", result.stdout)

    def test_smoke_github_actions_forwarding_without_generic_ci_flag(self):
        result, initial, setup, final, calls = self.run_smoke_firewall_fixture(ci="", github_actions="true")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(setup), 2)
        self.assertEqual(final, initial)
        self.assertEqual(sum(line.startswith("-D ") for line in calls), 2)

    def test_smoke_firewall_leaves_non_ci_and_non_docker_hosts_untouched(self):
        for ci, docker in [("", True), ("false", True), ("true", False)]:
            with self.subTest(ci=ci, docker=docker):
                result, initial, setup, final, calls = self.run_smoke_firewall_fixture(ci=ci, docker=docker)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(setup, initial)
                self.assertEqual(final, initial)
                self.assertFalse(any(line.startswith(("-I ", "-D ")) for line in calls))
                if ci != "true":
                    self.assertEqual(calls, [])

    def test_incus_sources_are_https(self):
        text = self.text(".config/incus/labby-image.yaml")
        self.assertNotIn("url: http://", text)
        self.assertNotIn("mirror: http://", text)
        self.assertIn("https://snapshot.ubuntu.com/ubuntu/", text)
        self.assertNotIn('uv" python install', text)

    def test_image_runtime_secret_guard_fails_without_printing_values(self):
        smoke = self.text("scripts/ci/smoke-incus-image.sh")
        section = smoke.split('log "checking image does not contain runtime secrets"', 1)[1].split('log "checking provision convergence"', 1)[0]
        command = re.search(r"-- sh -lc '(.*?)'", section, re.S).group(1)
        with tempfile.TemporaryDirectory() as directory:
            for path in ["/home/labby/.labby/.env", "/root/.labby/.env", "/run/labby-ts-authkey"]:
                command = command.replace(path, str(pathlib.Path(directory) / path.lstrip("/")))
            for name in ["TS_AUTHKEY", "LABBY_MCP_HTTP_TOKEN", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GITHUB_TOKEN", "GH_TOKEN", "NPM_TOKEN", "CARGO_REGISTRY_TOKEN"]:
                with self.subTest(name=name):
                    result = subprocess.run(["sh", "-c", command], env={"PATH": os.environ["PATH"], name: "private-sentinel\nsecond-private-line"}, capture_output=True, text=True, timeout=10)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(name, result.stderr)
                    self.assertNotIn("private-sentinel", result.stdout + result.stderr)
                    self.assertNotIn("second-private-line", result.stdout + result.stderr)
            empty = subprocess.run(["sh", "-c", command], env={"PATH": os.environ["PATH"], "TS_AUTHKEY": ""}, capture_output=True, text=True, timeout=10)
            self.assertNotEqual(empty.returncode, 0)
            self.assertIn("TS_AUTHKEY", empty.stderr)
            clean = subprocess.run(["sh", "-c", command], env={"PATH": os.environ["PATH"]}, capture_output=True, text=True, timeout=10)
            self.assertEqual(clean.returncode, 0, clean.stderr)

    def test_image_is_substrate_only_and_smoke_installs_candidate(self):
        image = self.text(".config/incus/labby-image.yaml")
        builder = self.text("scripts/ci/build-incus-image.sh")
        smoke = self.text("scripts/ci/smoke-incus-image.sh")
        workflow = self.text(".github/workflows/release.yml")
        self.assertNotIn("@@LABBY_BINARY@@", image)
        self.assertNotIn("path: /usr/local/bin/labby", image)
        self.assertNotIn("tar -xzf \"$linux_archive\"", builder)
        self.assertIn('incus_cmd file push "$smoke_binary"', smoke)
        self.assertIn('--local-binary "$smoke_binary"', smoke)
        self.assertNotIn("incus-candidate:", workflow)

    def incus_apt_repository(self):
        image = self.text(".config/incus/labby-image.yaml")
        repositories = image.split("  repositories:\n", 1)[1].split("  sets:\n", 1)[0]
        names = re.findall(r"^    - name: (.+)$", repositories, re.MULTILINE)
        self.assertEqual(names, ["sources.list"])
        release = re.search(r"^  release: (\S+)$", image, re.MULTILINE).group(1)
        sources = [line.strip().replace("{{ image.release }}", release)
                   for line in repositories.splitlines() if line.strip().startswith("deb ")]
        return sources

    def test_incus_apt_repository_replaces_bootstrap_sources_with_all_pinned_suites(self):
        self.assertEqual(self.incus_apt_repository(), [
            "deb [check-valid-until=no] https://snapshot.ubuntu.com/ubuntu/20260904T000000Z resolute main restricted universe multiverse",
            "deb [check-valid-until=no] https://snapshot.ubuntu.com/ubuntu/20260904T000000Z resolute-updates main restricted universe multiverse",
            "deb [check-valid-until=no] https://snapshot.ubuntu.com/ubuntu/20260904T000000Z resolute-security main restricted universe multiverse",
        ])

    def test_apt_accepts_replacement_but_rejects_duplicate_snapshot_options(self):
        apt_get = shutil.which("apt-get")
        if apt_get is None:
            if sys.platform.startswith("linux"):
                self.fail("Linux Incus contract tests require apt-get for source validation")
            self.skipTest("apt-get is unavailable on this non-Linux host")
        sources = "\n".join(self.incus_apt_repository()) + "\n"
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            apt = root / "etc/apt"
            for path in [apt / "sources.list.d", apt / "apt.conf.d",
                         root / "state/lists/partial", root / "cache/archives/partial", root / "log"]:
                path.mkdir(parents=True)
            config = apt / "apt.conf"
            config.write_text("")
            status = root / "state/status"
            status.write_text("")
            command = [apt_get, "-o", f"Dir={root}", "-o", f"Dir::Etc={apt}",
                       "-o", "Dir::Etc::main=apt.conf", "-o", "Dir::Etc::parts=apt.conf.d",
                       "-o", "Dir::Etc::sourcelist=sources.list",
                       "-o", "Dir::Etc::sourceparts=sources.list.d",
                       "-o", f"Dir::State={root / 'state'}", "-o", f"Dir::State::status={status}",
                       "-o", f"Dir::Cache={root / 'cache'}", "-o", f"Dir::Log={root / 'log'}",
                       "indextargets"]
            env = dict(os.environ, APT_CONFIG=str(config), LC_ALL="C")
            # Reproduce debootstrap's base entry plus distrobuilder's former ubuntu.list.
            baseline = apt / "sources.list"
            baseline.write_text("deb https://snapshot.ubuntu.com/ubuntu/20260904T000000Z resolute main\n")
            duplicate = apt / "sources.list.d/ubuntu.list"
            duplicate.write_text(sources)
            broken = subprocess.run(command, env=env, capture_output=True, text=True, timeout=30)
            self.assertEqual(broken.returncode, 100, broken.stderr)
            self.assertIn("Conflicting values set for option Check-Valid-Until", broken.stderr)
            # distrobuilder's special sources.list name replaces the baseline file.
            duplicate.unlink()
            baseline.write_text(sources)
            fixed = subprocess.run(command, env=env, capture_output=True, text=True, timeout=30)
            self.assertEqual(fixed.returncode, 0, fixed.stderr)
            self.assertNotIn("Conflicting values", fixed.stderr)

    def test_every_image_action_has_valid_bash_syntax(self):
        image = self.text(".config/incus/labby-image.yaml")
        actions = image.split("\nactions:\n", 1)[1].split("\nfiles:\n", 1)[0]
        lines = actions.splitlines()
        triggers = [line for line in lines if line.startswith("  - trigger:")]
        scripts = []
        for index, line in enumerate(lines):
            if line.startswith("    action:"):
                self.assertEqual(line, "    action: |-")
                body = []
                for content in lines[index + 1:]:
                    if content and not content.startswith("      "):
                        break
                    body.append(content[6:] if content else "")
                scripts.append("\n".join(body) + "\n")
        self.assertGreater(len(triggers), 0, "the image must contain provision actions")
        self.assertEqual(len(scripts), len(triggers), "every action must be syntax checked")
        self.assertTrue(any("# LABBY_PROVISION_ACTION: crgx" in script for script in scripts))
        bash = shutil.which("bash")
        self.assertIsNotNone(bash, "bash is required to validate image actions")
        # bash -n parses only: it must never execute provisioning or downloads.
        env = {key: value for key, value in os.environ.items()
               if key not in ("BASH_ENV", "ENV", "SHELLOPTS", "BASHOPTS")}
        for index, script in enumerate(scripts):
            marker = re.search(r"^# LABBY_(?:PROVISION|IMAGE)_ACTION: (.+)$", script, re.MULTILINE)
            self.assertIsNotNone(marker, f"missing action identity in script {index}")
            with self.subTest(action=marker.group(1)):
                self.assertTrue(script.startswith("#!/usr/bin/env bash\n"))
                result = subprocess.run([bash, "--noprofile", "--norc", "-n"],
                                        input=script, env=env, capture_output=True,
                                        text=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_tailscale_consumers_pass_pinned_version_to_installer(self):
        image = self.text(".config/incus/labby-image.yaml")
        install_lines = [line.strip() for line in image.splitlines()
                         if 'sh "$tmp/install.sh"' in line]
        self.assertEqual(len(install_lines), 1)
        bootstrap = self.text("scripts/incus-bootstrap.sh")
        self.assertIn('TAILSCALE_INSTALL_VERSION="1.102.3"', bootstrap)
        self.assertIn('run incus exec "$NAME" -- env TAILSCALE_VERSION="$TAILSCALE_INSTALL_VERSION" sh /tmp/labby-tailscale-install.sh', bootstrap)
        # Execute only the image's installer invocation against a shell-function
        # stub: observe its environment without running the downloaded installer.
        env = {key: value for key, value in os.environ.items()
               if key not in ("TAILSCALE_VERSION", "BASH_ENV", "ENV", "SHELLOPTS", "BASHOPTS")}
        harness = ("tmp=/fixture\n"
                   "sh() { printf '%s\\n' \"${TAILSCALE_VERSION-unset}\" \"$@\"; }\n"
                   + install_lines[0] + "\n")
        result = subprocess.run(["bash", "--noprofile", "--norc", "-c", harness],
                                env=env, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), ["1.102.3", "/fixture/install.sh"])

    def test_tailscale_downloads_are_immutable(self):
        for path in (".config/incus/labby-image.yaml", "scripts/incus-bootstrap.sh"):
            with self.subTest(path=path):
                text = self.text(path)
                self.assertNotIn("https://tailscale.com/install.sh", text)
                self.assertRegex(text, r"https://raw\.githubusercontent\.com/tailscale/tailscale/[0-9a-f]{40}/scripts/installer\.sh")

    def test_image_preflight_lint_runs_before_release(self):
        command = "shellcheck scripts/incus-bootstrap.sh scripts/ci/build-incus-image.sh scripts/ci/smoke-incus-image.sh"
        ci = self.text(".github/workflows/ci.yml")
        incus_job = ci.split("  incus-contract:", 1)[1].split("\n  verification-t0:", 1)[0]
        self.assertIn(command, incus_job)
        self.assertIn(command, self.text(".github/workflows/build-incus-image.yml"))

    def test_mise_installer_uses_versioned_release(self):
        image = self.text(".config/incus/labby-image.yaml")
        self.assertNotIn("https://mise.run", image)
        self.assertIn("https://github.com/jdx/mise/releases/download/v2026.9.1/install.sh", image)

    def test_operator_install_guidance_never_executes_mutable_urls(self):
        paths = ["README.md", "docs/PLUGINS.md", "docs/runtime/INCUS.md", "scripts/install.sh"]
        for path in paths:
            with self.subTest(path=path):
                text = self.text(path)
                self.assertNotRegex(text, r"raw\.githubusercontent\.com/[^\s]+/(?:main|master)/(?:scripts/)?install\.(?:sh|ps1)")
                self.assertNotRegex(text, r"curl[^\n]+\|\s*(?:ba)?sh")
        release = self.text(".github/workflows/release.yml")
        self.assertIn("labby-install.sh.sha256", release)
        self.assertRegex(release, r"subject-path:[\s\S]+labby-install\.sh")
        bootstrap = self.text("scripts/incus-bootstrap.sh")
        self.assertNotRegex(bootstrap, r"curl[^\n]+\|\s*(?:ba)?sh")
        bootstrap_download = next(line for line in bootstrap.splitlines() if "curl -fsSL" in line)
        self.assertIn("--connect-timeout", bootstrap_download)
        self.assertIn("--max-time", bootstrap_download)
        supply = json.loads(self.text(".config/incus/provision-supply.json"))["tailscale_installer"]
        self.assertIn(supply["version"], bootstrap)
        self.assertIn(supply["sha256"], bootstrap)
        readiness = next(line for line in bootstrap.splitlines() if 'incus exec "$NAME" -- curl -fsS' in line and ">/dev/null" in line)
        self.assertIn("--connect-timeout", readiness)
        self.assertIn("--max-time", readiness)

        installer = self.text("scripts/install.sh")
        for line in installer.splitlines():
            if "curl -fsSL" in line:
                self.assertIn("--connect-timeout", line)
                self.assertIn("--max-time", line)
        windows = self.text("scripts/install.ps1")
        for line in windows.splitlines():
            if "Invoke-RestMethod" in line or "Invoke-WebRequest" in line:
                self.assertIn("-TimeoutSec", line)
        windows_ci = self.text(".github/workflows/ci.yml")
        for line in windows_ci.splitlines():
            if "Invoke-WebRequest" in line:
                self.assertIn("-TimeoutSec", line)

        cargo_deny_path = "scripts/ci/install-pinned-cargo-deny.sh"
        self.assertEqual(windows_ci.count(f'bash {cargo_deny_path} "$tool_dir"'), 2)
        cargo_deny_installer = self.text(cargo_deny_path)
        self.assertIn("--connect-timeout", cargo_deny_installer)
        self.assertIn("--max-time", cargo_deny_installer)
        self.assertLess(
            cargo_deny_installer.index("sha256sum --check --strict"),
            cargo_deny_installer.index("tar -xzf"),
        )

        incus_smoke = self.text("scripts/ci/smoke-incus-image.sh")
        readiness_probes = [
            line for line in incus_smoke.splitlines()
            if "curl -fsS" in line and "/ready" in line
        ]
        self.assertEqual(len(readiness_probes), 2)
        for probe in readiness_probes:
            self.assertIn("--connect-timeout", probe)
            self.assertIn("--max-time", probe)

    def test_every_incus_supply_pin_is_bound_into_the_image_definition(self):
        image = self.text(".config/incus/labby-image.yaml")
        supply = json.loads(self.text(".config/incus/provision-supply.json"))
        for name, item in supply.items():
            with self.subTest(name=name):
                self.assertIn(item["version"], image)
                proof = item.get("sha256") or item.get("integrity")
                if proof:
                    self.assertIn(proof, image)
                if source_commit := item.get("source_commit"):
                    self.assertRegex(source_commit, r"^[0-9a-f]{40}$")
                    self.assertIn(source_commit, image)
        self.assertNotIn("latest-v", image)
        self.assertNotIn("?mode=json", image)
        self.assertNotRegex(image, r"curl[^\n]+\|\s*(?:ba)?sh")

        workflow = self.text(".github/workflows/build-incus-image.yml")
        distrobuilder_download = workflow[workflow.index("curl --fail"):workflow.index("printf '%s  %s")]
        self.assertIn("--connect-timeout", distrobuilder_download)
        self.assertIn("--max-time", distrobuilder_download)

    def test_mutated_supply_classes_fail_binding(self):
        image = self.text(".config/incus/labby-image.yaml")
        supply = json.loads(self.text(".config/incus/provision-supply.json"))
        for name, item in supply.items():
            mutated = dict(item)
            field = "sha256" if "sha256" in item else "integrity" if "integrity" in item else "version"
            mutated[field] = "0" * 64 if field == "sha256" else "mutated"
            with self.subTest(name=name):
                self.assertNotIn(mutated[field], image)

    def test_supply_validator_rejects_real_mutations_and_is_cache_independent(self):
        validator = ROOT / "scripts/ci/validate-supply-manifest.py"
        identities = []
        for _ in range(2):
            with tempfile.TemporaryDirectory() as directory:
                root = pathlib.Path(directory)
                for path in [".config/incus/provision-supply.json", ".config/incus/labby-image.yaml"]:
                    destination = root / path
                    destination.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(ROOT / path, destination)
                result = subprocess.run([validator, "--root", root, "--emit-identity"], capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                identities.append(result.stdout.strip())
        self.assertEqual(identities[0], identities[1])

        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            for path in [".config/incus/provision-supply.json", ".config/incus/labby-image.yaml"]:
                destination = root / path
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / path, destination)
            manifest = root / ".config/incus/provision-supply.json"
            manifest.write_text(manifest.read_text().replace("077e1a0777", "0000000000", 1))
            result = subprocess.run([validator, "--root", root], capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)

        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            for path in [".config/incus/provision-supply.json", ".config/incus/labby-image.yaml"]:
                destination = root / path
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / path, destination)
            manifest = root / ".config/incus/provision-supply.json"
            supply = json.loads(manifest.read_text())
            supply["node"]["version"] = supply["uv"]["version"]
            supply["node"]["sha256"] = supply["uv"]["sha256"]
            manifest.write_text(json.dumps(supply))
            result = subprocess.run([validator, "--root", root], capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0, "cross-bound Incus supply was accepted")

        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            for path in [".config/incus/provision-supply.json", ".config/incus/labby-image.yaml"]:
                destination = root / path
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / path, destination)
            manifest = root / ".config/incus/provision-supply.json"
            supply = json.loads(manifest.read_text())
            supply["rust"], supply["go"] = supply["go"], supply["rust"]
            manifest.write_text(json.dumps(supply))
            result = subprocess.run([validator, "--root", root], capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0, "whole rust/go supply objects were cross-bound")

        for source_commit, diagnostic in [
            ("malformed", "invalid source commit"),
            (42, "invalid source commit"),
            ("0" * 40, "does not consume exact manifest entry chezmoi_installer"),
        ]:
            with self.subTest(source_commit=source_commit), tempfile.TemporaryDirectory() as directory:
                root = pathlib.Path(directory)
                for path in [".config/incus/provision-supply.json", ".config/incus/labby-image.yaml"]:
                    destination = root / path
                    destination.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(ROOT / path, destination)
                manifest = root / ".config/incus/provision-supply.json"
                supply = json.loads(manifest.read_text())
                supply["chezmoi_installer"]["source_commit"] = source_commit
                manifest.write_text(json.dumps(supply))
                result = subprocess.run([validator, "--root", root], capture_output=True, text=True, timeout=10)
                self.assertNotEqual(result.returncode, 0, "invalid or unbound source commit was accepted")
                self.assertIn(diagnostic, result.stderr)

    def test_incus_pointer_uses_one_leased_generation_manifest(self):
        text = self.text("scripts/ci/promote-incus-pointer.sh")
        self.assertIn("generation.json", text)
        self.assertIn("--force-with-lease", text)
        self.assertNotIn("git push -f ", text)
        self.assertNotIn('release upload "$rolling_tag"', text)
        self.assertIn('release upload "$release_tag"', text)
        self.assertIn("ls-remote", text)
        self.assertIn('write_state "prepared"', text)
        self.assertIn('write_state "promoted"', text)

    def test_image_release_manifest_rejects_changed_or_extra_assets(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            image = root / "labby-incus-x86_64-unknown-linux-gnu.tar.xz"
            image.write_bytes(b"qualified image")
            digest = hashlib.sha256(image.read_bytes()).hexdigest()
            (root / f"{image.name}.sha256").write_text(f"{digest}  {image.name}\n")
            (root / "SHA256SUMS").write_text(f"{digest}  ./{image.name}\n")
            commit = "a" * 40
            subprocess.run([
                "python3", str(ROOT / "scripts/ci/create-incus-image-manifest.py"),
                "--tag", f"incus-{commit}", "--commit", commit,
                "--repository", "dinglebear-ai/labby", "--directory", str(root),
            ], check=True)
            verify = ["python3", str(ROOT / "scripts/ci/verify-incus-image-manifest.py"), str(root)]
            self.assertEqual(0, subprocess.run(verify, check=False).returncode)
            image.write_bytes(b"changed image")
            self.assertNotEqual(0, subprocess.run(verify, check=False, capture_output=True).returncode)
            image.write_bytes(b"qualified image")
            (root / "extra").write_bytes(b"unlisted")
            self.assertNotEqual(0, subprocess.run(verify, check=False, capture_output=True).returncode)

    def test_incus_pointer_receipt_drives_leased_rollback(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            bin_dir = root / "bin"
            fixture = root / "fixture"
            receipt = root / "receipt"
            bin_dir.mkdir()
            fixture.mkdir()
            artifact = fixture / "labby-incus.tar.gz"
            sbom = fixture / "labby-incus.spdx.json"
            artifact.write_bytes(b"incus-image")
            sbom.write_bytes(b"{}")
            digest = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
            manifest = {
                "subjects": [{
                    "name": artifact.name, "size": artifact.stat().st_size,
                    "sha256": digest(artifact),
                    "sbom": {"name": sbom.name, "size": sbom.stat().st_size, "sha256": digest(sbom)},
                }],
                "distributions": {"incus": {"asset": artifact.name, "sha256": digest(artifact)}},
            }
            (fixture / "release-manifest.json").write_text(json.dumps(manifest))
            remote = root / "remote"
            local = root / "local"
            remote.write_text("a" * 40)
            git = bin_dir / "git"
            git.write_text("""#!/usr/bin/env bash
set -euo pipefail
case $1 in
  fetch)
    spec=${!#}; object=${spec%%:*}; ref=${spec#*:}
    test "$object" = "$(cat "$FAKE_REMOTE")"
    [[ $ref == refs/labby-release-rollback/* ]]
    printf '%s\\n' "$object" >"$FAKE_RECOVERY"
    printf '%s\\n' "$ref" >"$FAKE_RECOVERY_NAME" ;;
  rev-parse)
    test "$2" = "$(cat "$FAKE_RECOVERY_NAME")"
    cat "$FAKE_RECOVERY" ;;
  show) printf '[workspace.package]\\nversion = "%s"\\n' "${FAKE_PREVIOUS_VERSION:-1.2.2}" ;;
  ls-remote) test ! -s "$FAKE_REMOTE" || printf '%s\\trefs/tags/labby-incus-latest\\n' "$(<"$FAKE_REMOTE")" ;;
  update-ref) test "$2" = refs/tags/labby-incus-latest; printf '%s\\n' "$3" >"$FAKE_LOCAL" ;;
  push)
    expected=; ref=${!#}
    for arg in "$@"; do case $arg in --force-with-lease=*) expected=${arg##*:};; esac; done
    current=$(cat "$FAKE_REMOTE")
    test "$current" = "$expected"
    if [[ $ref == :* ]]; then : >"$FAKE_REMOTE"; else cp "$FAKE_LOCAL" "$FAKE_REMOTE"; fi ;;
  *) exit 64 ;;
esac
""")
            git.chmod(0o755)
            gh = bin_dir / "gh"
            gh.write_text("""#!/usr/bin/env bash
set -euo pipefail
if [[ $1 == release && $2 == download ]]; then
  for arg in "$@"; do [[ $arg != generation.json ]] || exit 1; done
  while (($#)); do [[ $1 != --dir ]] || { cp "$FAKE_FIXTURE"/* "$2/"; exit 0; }; shift; done
elif [[ $1 == release && $2 == upload ]]; then
  exit 0
fi
exit 64
""")
            gh.chmod(0o755)
            env = {
                **os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}",
                "FAKE_REMOTE": str(remote), "FAKE_LOCAL": str(local),
                "FAKE_RECOVERY": str(root / "recovery-object"), "FAKE_RECOVERY_NAME": str(root / "recovery-ref"),
                "FAKE_FIXTURE": str(fixture), "GH_BIN": str(gh), "GH_TOKEN": "test",
                "GITHUB_REPOSITORY": "example/labby", "GITHUB_SHA": "b" * 40,
                "RELEASE_TAG": "v1.2.3", "INCUS_POINTER_RECEIPT": str(receipt),
            }
            script = ROOT / "scripts/ci/promote-incus-pointer.sh"
            subprocess.run([script, "promote"], env=env, check=True)
            self.assertEqual((receipt / "state").read_text().strip(), "promoted")
            self.assertEqual(remote.read_text().strip(), "b" * 40)
            self.assertEqual((receipt / "previous-ref").read_text().strip(), "refs/labby-release-rollback/v1.2.3")
            self.assertEqual((root / "recovery-object").read_text().strip(), "a" * 40)
            # A corrupt retained object must not be used for rollback.
            (root / "recovery-object").write_text("c" * 40)
            self.assertNotEqual(subprocess.run([script, "rollback"], env=env, capture_output=True).returncode, 0)
            self.assertEqual(remote.read_text().strip(), "b" * 40)
            (root / "recovery-object").write_text("a" * 40)
            subprocess.run([script, "rollback"], env=env, check=True)
            self.assertEqual((receipt / "state").read_text().strip(), "rolled-back")
            self.assertEqual(remote.read_text().strip(), "a" * 40)

            (receipt / "state").write_text("prepared\n")
            subprocess.run([script, "rollback"], env=env, check=True)
            self.assertEqual(remote.read_text().strip(), "a" * 40)

            # Stable generation checks must reject a stale or invalid candidate
            # before changing the remote pointer or creating a prepared receipt.
            for candidate, previous in [("v1.2.3", "1.2.4"), ("v1.2.3-rc.1", "1.2.2"), ("v1.2.3", "invalid")]:
                with self.subTest(candidate=candidate, previous=previous):
                    rejected_receipt = root / f"rejected-{candidate}-{previous}"
                    rejected = subprocess.run(
                        [script, "promote"],
                        env={**env, "RELEASE_TAG": candidate, "FAKE_PREVIOUS_VERSION": previous,
                             "INCUS_POINTER_RECEIPT": str(rejected_receipt)},
                        capture_output=True, text=True,
                    )
                    self.assertNotEqual(rejected.returncode, 0)
                    self.assertEqual(remote.read_text().strip(), "a" * 40)
                    self.assertFalse((rejected_receipt / "state").exists())

            # A crash after the CAS but before the final receipt write must
            # still be recognized as a partial promotion and rolled back.
            remote.write_text("b" * 40)
            (receipt / "state").write_text("prepared\n")
            subprocess.run([script, "rollback"], env=env, check=True)
            self.assertEqual(remote.read_text().strip(), "a" * 40)

    def test_incus_supply_downloads_have_connection_and_total_deadlines(self):
        text = self.text(".config/incus/labby-image.yaml")
        downloads = [
            line for line in text.splitlines()
            if re.search(r"(?:^|&&\s+)curl\s+-", line.strip())
        ]
        self.assertGreater(len(downloads), 0)
        for line in downloads:
            self.assertIn("--connect-timeout", line)
            self.assertIn("--max-time", line)


if __name__ == "__main__":
    unittest.main()
