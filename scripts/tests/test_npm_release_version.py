"""Verify a release bump updates the npm version without changing dependencies."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[2]


class NpmReleaseVersionTest(unittest.TestCase):
    def test_next_release_updates_the_package_version(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            directory = root / 'packages/labby-mcp'
            directory.mkdir(parents=True)
            (directory / 'package.json').write_text(json.dumps({
                'name': 'labby-mcp', 'version': '2.5.0', 'dependencies': {'fixture': '1.2.3'}}))
            subprocess.run(['python3', str(REPO / 'scripts/sync-npm-release-version.py'),
                            str(root), '2.6.0'], check=True, timeout=10)
            manifest = json.loads((directory / 'package.json').read_text())
            self.assertEqual(manifest['version'], '2.6.0')
            self.assertEqual(manifest['dependencies'], {'fixture': '1.2.3'})
            # Repeating the same bump is byte-stable.
            before = {path: path.read_bytes() for path in root.rglob('*.json')}
            subprocess.run(['python3', str(REPO / 'scripts/sync-npm-release-version.py'),
                            str(root), '2.6.0'], check=True, timeout=10)
            self.assertTrue(all(path.read_bytes() == value for path, value in before.items()))


if __name__ == '__main__':
    unittest.main()
