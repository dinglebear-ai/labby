"""Real Git fixtures for the installer commit that the README pins."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_installer_pin import INSTALLER, READMES, check, selected_release

ROOT = Path(__file__).resolve().parents[2]
CURRENT = (ROOT / INSTALLER).read_text()


class InstallerPin(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.git('init', '-b', 'main', '--quiet')
        self.git('config', 'user.name', 'Pin fixture')
        self.git('config', 'user.email', 'pin@example.invalid')
        for name in (*READMES, INSTALLER):
            (self.root / name).parent.mkdir(parents=True, exist_ok=True)
        self.pin('0' * 40)
        self.first = self.change_installer('first')

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.root, text=True, stderr=subprocess.PIPE, timeout=15).strip()

    def commit(self):
        self.git('add', '--all')
        self.git('commit', '--quiet', '--allow-empty', '-m', 'fixture')
        return self.git('rev-parse', 'HEAD')

    def change_installer(self, note, text=CURRENT):
        (self.root / INSTALLER).write_text(f'{text}\n# {note}\n')
        return self.commit()

    def pin(self, commit):
        for name in READMES:
            (self.root / name).write_text(f'https://raw.githubusercontent.com/dinglebear-ai/labby/{commit}/{INSTALLER}\n')

    def test_accepts_the_current_installer(self):
        self.pin(self.first)
        self.commit()
        self.assertIsNone(check(self.root, 'main'))

    def test_a_branch_that_changes_the_installer_pins_the_main_revision_it_replaces(self):
        second = self.change_installer('second')
        self.git('checkout', '--quiet', '-b', 'change')
        self.pin(self.first)
        self.change_installer('third')
        self.change_installer('fourth')
        with self.assertRaisesRegex(ValueError, f'more than one revision old; pin {second}'):
            check(self.root, 'main')
        self.pin(second)
        self.commit()
        self.assertIsNone(check(self.root, 'main'))

    def test_main_may_lag_by_one_revision_with_a_warning(self):
        self.pin(self.first)
        second = self.change_installer('second')
        self.assertIn(f'move the pin to {second}', check(self.root, 'main'))
        self.git('checkout', '--quiet', '-b', 'unrelated')
        (self.root / 'other').write_text('other')
        self.commit()
        self.assertIn(f'move the pin to {second}', check(self.root, 'main'))
        self.git('checkout', '--quiet', 'main')
        third = self.change_installer('third')
        with self.assertRaisesRegex(ValueError, f'pin {third}'):
            check(self.root, 'main')

    def test_rejects_unknown_mutable_and_disagreeing_pins(self):
        self.pin('0' * 40)
        with self.assertRaisesRegex(ValueError, 'not in the history'):
            check(self.root, 'main')
        self.pin('main')
        with self.assertRaisesRegex(ValueError, 'one full commit SHA'):
            check(self.root, 'main')
        self.pin(self.first)
        (self.root / READMES[1]).write_text(f'raw.githubusercontent.com/dinglebear-ai/labby/{"1" * 40}/{INSTALLER}')
        with self.assertRaisesRegex(ValueError, 'one full commit SHA'):
            check(self.root, 'main')

    def test_rejects_an_installer_that_selects_a_prerelease(self):
        first_listed = ('#!/bin/sh\ncurl -o "$HOME/list" -w x "https://api.github.com/repos/a/b/releases?page=1"\n'
                        'echo "resolved latest binary release to $(jq -r ".[0].tag_name" "$HOME/list")" >&2\n')
        self.assertEqual('v1.0.0', selected_release(CURRENT))
        self.pin(self.change_installer('first listed', first_listed))
        self.commit()
        with self.assertRaisesRegex(ValueError, 'selects v2.0.0-dev.1 instead of the newest stable'):
            check(self.root, 'main')


if __name__ == '__main__':
    unittest.main()
