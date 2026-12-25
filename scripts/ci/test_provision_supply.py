#!/usr/bin/env python3
"""Contracts for the pinned downloads that `labby setup --provision` runs."""
import importlib.util
import json
import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
CONFIG = ".config/provision/labby-host.yaml"
SUPPLY = ".config/provision/provision-supply.json"
VALIDATOR = ROOT / "scripts/ci/validate-supply-manifest.py"


class ProvisionSupply(unittest.TestCase):
    @staticmethod
    def text(path):
        return (ROOT / path).read_text()

    def validate(self, mutate=None):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            for path in (SUPPLY, CONFIG):
                destination = root / path
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / path, destination)
            if mutate:
                manifest = root / SUPPLY
                supply = json.loads(manifest.read_text())
                mutate(supply)
                manifest.write_text(json.dumps(supply))
            return subprocess.run([VALIDATOR, "--root", root, "--emit-identity"],
                                  capture_output=True, text=True, timeout=10)

    def test_every_action_has_valid_bash_syntax(self):
        actions = self.text(CONFIG).split("\nactions:\n", 1)[1]
        scripts = ["\n".join(line[6:] for line in block.splitlines()) + "\n"
                   for block in actions.split("  - action: |-\n")[1:]]
        self.assertEqual(len(scripts), actions.count("  - action:"))
        self.assertTrue(any("# LABBY_PROVISION_ACTION: crgx" in script for script in scripts))
        # bash -n parses only: it must never execute provisioning or downloads.
        env = {key: value for key, value in os.environ.items()
               if key not in ("BASH_ENV", "ENV", "SHELLOPTS", "BASHOPTS")}
        for index, script in enumerate(scripts):
            marker = re.search(r"^# LABBY_PROVISION_ACTION: (.+)$", script, re.MULTILINE)
            self.assertIsNotNone(marker, f"missing action identity in script {index}")
            with self.subTest(action=marker.group(1)):
                self.assertTrue(script.startswith("#!/usr/bin/env bash\n"))
                result = subprocess.run(["bash", "--noprofile", "--norc", "-n"], input=script,
                                        env=env, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_documented_root_packages_match_the_plan(self):
        # docs-check runs this for a change to the page; CI routes a change to
        # the plan alone here.
        spec = importlib.util.spec_from_file_location(
            "check_product_docs", ROOT / "scripts/check-product-docs.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        failures = []
        module.validate_provisioning_packages(failures)
        self.assertEqual(failures, [])

    def test_downloads_are_pinned_and_bounded(self):
        text = self.text(CONFIG)
        self.assertNotIn("url: http://", text)
        self.assertNotIn("https://tailscale.com/install.sh", text)
        self.assertRegex(text, r"https://raw\.githubusercontent\.com/tailscale/tailscale/[0-9a-f]{40}/scripts/installer\.sh")
        self.assertNotIn("https://mise.run", text)
        self.assertIn("https://github.com/jdx/mise/releases/download/v2026.9.1/install.sh", text)
        self.assertNotRegex(text, r"curl[^\n]+\|\s*(?:ba)?sh")
        downloads = [line for line in text.splitlines() if re.search(r"(?:^|&&\s+)curl\s+-", line.strip())]
        self.assertGreater(len(downloads), 0)
        for line in downloads:
            self.assertIn("--connect-timeout", line)
            self.assertIn("--max-time", line)

    def test_tailscale_installer_receives_the_pinned_version(self):
        version = json.loads(self.text(SUPPLY))["tailscale_installer"]["version"]
        install_lines = [line.strip() for line in self.text(CONFIG).splitlines()
                         if 'sh "$tmp/install.sh"' in line]
        self.assertEqual(len(install_lines), 1)
        # Run only the installer invocation, against a shell-function stub.
        env = {key: value for key, value in os.environ.items()
               if key not in ("TAILSCALE_VERSION", "BASH_ENV", "ENV", "SHELLOPTS", "BASHOPTS")}
        harness = ("tmp=/fixture\n"
                   "sh() { printf '%s\\n' \"${TAILSCALE_VERSION-unset}\" \"$@\"; }\n"
                   + install_lines[0] + "\n")
        result = subprocess.run(["bash", "--noprofile", "--norc", "-c", harness],
                                env=env, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), [version, "/fixture/install.sh"])

    def test_validator_accepts_the_reviewed_pins_deterministically(self):
        first, second = self.validate(), self.validate()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(first.stdout, second.stdout)

    def test_validator_rejects_drift_and_cross_bound_entries(self):
        def drift(supply):
            supply["uv"]["sha256"] = "0" * 64

        def cross_bind(supply):
            supply["node"].update(version=supply["uv"]["version"], sha256=supply["uv"]["sha256"])

        def swap(supply):
            supply["rust"], supply["go"] = supply["go"], supply["rust"]

        def missing(supply):
            del supply["codex"]

        for mutate in (drift, cross_bind, swap, missing):
            with self.subTest(mutation=mutate.__name__):
                self.assertNotEqual(self.validate(mutate).returncode, 0)

        for source_commit, diagnostic in (
            ("malformed", "invalid source commit"),
            (42, "invalid source commit"),
            ("0" * 40, "does not consume exact manifest entry chezmoi_installer"),
        ):
            with self.subTest(source_commit=source_commit):
                result = self.validate(
                    lambda supply: supply["chezmoi_installer"].update(source_commit=source_commit))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(diagnostic, result.stderr)


class InstallerDownloads(unittest.TestCase):
    """Download bounds for the published installers and CI's own fetches."""

    @staticmethod
    def text(path):
        return (ROOT / path).read_text()

    def test_operator_install_guidance_never_executes_mutable_urls(self):
        for path in ("README.md", "docs/PLUGINS.md", "scripts/install.sh"):
            with self.subTest(path=path):
                text = self.text(path)
                self.assertNotRegex(text, r"raw\.githubusercontent\.com/[^\s]+/(?:main|master)/(?:scripts/)?install\.(?:sh|ps1)")
                self.assertNotRegex(text, r"curl[^\n]+\|\s*(?:ba)?sh")
        release = self.text(".github/workflows/release.yml")
        self.assertIn("labby-install.sh.sha256", release)
        self.assertRegex(release, r"subject-path:[\s\S]+labby-install\.sh")

    def test_installer_downloads_are_bounded(self):
        for line in self.text("scripts/install.sh").splitlines():
            if "curl -fsSL" in line:
                self.assertIn("--connect-timeout", line)
                self.assertIn("--max-time", line)
        for line in self.text("scripts/install.ps1").splitlines():
            if "Invoke-RestMethod" in line or "Invoke-WebRequest" in line:
                self.assertIn("-TimeoutSec", line)

    def test_ci_downloads_are_bounded_and_verified_before_extraction(self):
        ci = self.text(".github/workflows/ci.yml")
        for line in ci.splitlines():
            if "Invoke-WebRequest" in line:
                self.assertIn("-TimeoutSec", line)
        path = "scripts/ci/install-pinned-cargo-deny.sh"
        self.assertEqual(ci.count(f'bash {path} "$tool_dir"'), 2)
        installer = self.text(path)
        self.assertIn("--connect-timeout", installer)
        self.assertIn("--max-time", installer)
        self.assertLess(installer.index("sha256sum --check --strict"), installer.index("tar -xzf"))


if __name__ == "__main__":
    unittest.main()
