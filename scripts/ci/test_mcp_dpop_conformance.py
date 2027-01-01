"""Checks for the DPoP conformance driver that need no Labby."""
import json
from pathlib import Path
import sys
import tempfile
import unittest

from scripts.ci.mcp_dpop_conformance import grade
from scripts.ci.mcp_extension_conformance import PINS

RUNNER = """
const fs = require("fs"), path = require("path");
const out = process.argv[process.argv.indexOf("--output-dir") + 1];
for (let i = 0; i < Number(process.env.REPORTS); i++) {
  const directory = path.join(out, `auth/dpop-${i}`);
  fs.mkdirSync(directory, {recursive: true});
  fs.writeFileSync(path.join(directory, "checks.json"), '[{"id": "a", "status": "SUCCESS"}]');
}
process.exitCode = Number(process.env.EXIT || 0);
"""


class DpopConformanceTests(unittest.TestCase):
    def test_the_pin_names_an_existing_patch_and_driver(self):
        pin = json.loads(PINS.read_text())["runners"]["dpop"]
        self.assertRegex(pin["commit"], r"^[0-9a-f]{40}$")
        self.assertTrue((PINS.parent / pin["patch"]).is_file())
        self.assertTrue((Path(__file__).resolve().parents[2] / pin["driver"]).is_file())

    def test_only_the_one_report_of_this_run_counts(self):
        with tempfile.TemporaryDirectory() as directory:
            runner, output = Path(directory) / "runner", Path(directory) / "out"
            (runner / "dist").mkdir(parents=True)
            (runner / "dist/index.js").write_text(RUNNER)
            stale = output / "auth-dpop/auth/dpop-old/checks.json"
            stale.parent.mkdir(parents=True)
            stale.write_text("[]")
            checks = grade(runner, output, "auth/dpop", ["client"], {"REPORTS": "1"})
            self.assertEqual([check["id"] for check in checks], ["a"])
            with self.assertRaises(RuntimeError):
                grade(runner, output, "auth/dpop", ["client"], {"REPORTS": "1", "EXIT": "1"})
            for reports in ("0", "2"):
                with self.assertRaises(RuntimeError):
                    grade(runner, output, "auth/dpop", ["client"], {"REPORTS": reports})


if __name__ == "__main__":
    sys.exit(unittest.main())
