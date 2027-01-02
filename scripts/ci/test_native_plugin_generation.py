#!/usr/bin/env python3
"""Check generated Skill packages and the metadata every plugin declares."""

import importlib.util
import json
import pathlib
import re
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "native_plugins", ROOT / "scripts/generate-native-plugins.py"
)
assert SPEC and SPEC.loader
generator = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(generator)


class NativePluginGenerationTest(unittest.TestCase):
    def test_packages_preserve_skill_sources_without_local_python_caches(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = pathlib.Path(scratch)
            source = root / "source"
            scripts = source / "example/scripts"
            scripts.mkdir(parents=True)
            (source / "example/SKILL.md").write_text("# Example\n")
            (scripts / "helper.py").write_text("print('example')\n")
            (scripts / "__pycache__").mkdir()
            (scripts / "__pycache__/helper.cpython-314.pyc").write_bytes(b"cache")
            (scripts / "legacy.pyc").write_bytes(b"cache")

            # Stand in for APM: install the staged source the way it would.
            def install(_command, cwd, **_options):
                staged = pathlib.Path(cwd).parent / "source/.apm/skills"
                shutil.copytree(staged, pathlib.Path(cwd) / ".agents/skills")
                return subprocess.CompletedProcess([], 0)

            with (
                patch.object(generator, "SOURCE", source),
                patch.object(generator.subprocess, "run", install),
            ):
                generator.build("codex", root / "output")
            for package in [root / "output/skills", root / "output/.agents/skills"]:
                self.assertEqual((package / "example/SKILL.md").read_text(), "# Example\n")
                self.assertEqual((package / "example/scripts/helper.py").read_text(), "print('example')\n")
                self.assertFalse((package / "example/scripts/__pycache__").exists())
                self.assertFalse((package / "example/scripts/legacy.pyc").exists())

    def test_plugins_and_packages_declare_the_repository_license(self):
        license = re.search(
            r'^license = "([^"]+)"$', (ROOT / "Cargo.toml").read_text(), re.MULTILINE
        ).group(1)
        plugins = sorted((ROOT / "plugins").glob("**/plugin.json"))
        self.assertIn(ROOT / "plugins/install-labby/.claude-plugin/plugin.json", plugins)
        self.assertIn(ROOT / "plugins/labby/.claude-plugin/plugin.json", plugins)
        packages = [ROOT / "packages/labby-mcp/package.json", ROOT / "apps/web/package.json"]
        declared = {path: json.loads(path.read_text()).get("license") for path in plugins + packages}
        for path in [ROOT / "apm.yml", ROOT / "plugins/labby/apm.yml"]:
            found = re.search(r"^license: (\S+)$", path.read_text(), re.MULTILINE)
            declared[path] = found and found.group(1)
        for path, value in declared.items():
            with self.subTest(manifest=str(path.relative_to(ROOT))):
                self.assertEqual(value, license)

    def test_installer_plugin_suggests_the_address_a_fresh_setup_uses(self):
        setup = (ROOT / "crates/labby/src/cli/setup/onboarding.rs").read_text()
        port = re.search(r"^const DEFAULT_PORT: u16 = (\d+);$", setup, re.MULTILINE).group(1)
        address = f"http://localhost:{port}"
        plugin = ROOT / "plugins/install-labby"
        manifest = json.loads((plugin / ".claude-plugin/plugin.json").read_text())
        self.assertEqual(manifest["userConfig"]["server_url"]["default"], address)
        for guide in [plugin / "README.md", ROOT / "docs/PLUGINS.md"]:
            self.assertIn(f"`{address}`", guide.read_text(), str(guide.relative_to(ROOT)))


if __name__ == "__main__":
    unittest.main()
