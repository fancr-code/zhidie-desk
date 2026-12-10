from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name('source_boundary.py').resolve()
DART = 'flutter/lib/zhidie/example.dart'
INSTALLER = 'res/zhidie/lan-linux/install.sh'
PRIVATE_FLAG = '--zhidie' + '-t3'
PRIVATE_FILE = 'elsewhere/other/' + 'zhidie_' + 'bridge.demo'


class SourceBoundaryTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repo = Path(directory.name)
        self.git('init', '-q')

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.repo, text=True).strip()

    def write(self, filename, content):
        path = self.repo / filename
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding='utf-8')
        self.git('add', '--', filename)

    def check(self, *args, stdin=None):
        return subprocess.run([sys.executable, SCRIPT, *args], cwd=self.repo,
                              input=stdin, capture_output=True, text=True)

    def test_private_path_and_content_outside_old_directories(self):
        self.write(PRIVATE_FILE, 'sample')
        self.write('docs/example.md', PRIVATE_FLAG.upper())
        result = self.check()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f'{PRIVATE_FILE}: private filename', result.stderr)
        self.assertIn('docs/example.md: private command-line flag', result.stderr)

    def test_only_customer_text_is_flagged(self):
        self.write(DART, "// 'Tailscale'\n/* a /* nested */ 'Tailscale' */\n"
                         "const tailscaleControl = 'other software';\n"
                         "final message = 'Found ${tailscaleControl}';\n")
        self.write(INSTALLER, "# echo 'Tailscale'\n"
                             "quiet systemctl is-active tailscaled.service\n")
        self.assertEqual(self.check().returncode, 0)
        self.write(DART, "const message = r'''First line\nTailscale''';\n")
        self.write(INSTALLER, "warning='Tailscale detected'\n"
                             "check || printf '%s\\n' \"$warning\" >&2\n")
        result = self.check()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f'{DART}: upstream brand', result.stderr)
        self.assertIn(f'{INSTALLER}: upstream brand', result.stderr)
        self.write(DART, "final nested = 'Found ${format('Tailscale')}';\n")
        self.assertIn(f'{DART}: upstream brand', self.check().stderr)

    def test_pre_push_checks_the_commits_even_after_working_tree_fix(self):
        self.write('docs/example.md', PRIVATE_FLAG)

        def commit(*parents):
            return self.git('-c', 'user.name=Guard Test', '-c', 'user.email=test@example.com',
                            'commit-tree', self.git('write-tree'), *parents, '-m', 'Fixture')
        bad = commit()
        self.write('docs/example.md', 'clean')
        tip = commit('-p', bad)
        self.assertEqual(self.check().returncode, 0)
        result = self.check('--pre-push', 'origin',
                            stdin=f'refs/heads/main {tip} refs/heads/main {"0" * 40}\n')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f'{bad}: docs/example.md: private command-line flag', result.stderr)

    def test_pre_push_accepts_old_guard_pattern_and_old_wording_in_history(self):
        def commit(*parents):
            return self.git('-c', 'user.name=Guard Test', '-c', 'user.email=test@example.com',
                            'commit-tree', self.git('write-tree'), *parents, '-m', 'Fixture')
        # Older commits: the old guard spelled the flag out, and customer text still had the brand.
        self.write('res/zhidie/local_check.ps1', f"Select-String '{PRIVATE_FLAG}'")
        self.write(DART, "const message = 'Tailscale';\n")
        old = commit()
        self.write('res/zhidie/local_check.ps1', 'python res/zhidie/source_boundary.py')
        self.write(DART, "const message = 'other software';\n")
        tip = commit('-p', old)
        push = f'refs/heads/main {tip} refs/heads/main {"0" * 40}\n'
        self.assertEqual(self.check('--pre-push', 'origin', stdin=push).returncode, 0)
        # The same content at the tip is still refused.
        push = f'refs/heads/main {old} refs/heads/main {"0" * 40}\n'
        result = self.check('--pre-push', 'origin', stdin=push)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn('res/zhidie/local_check.ps1: private command-line flag', result.stderr)
        self.assertIn(f'{DART}: upstream brand', result.stderr)

    def test_package_checks_untracked_files(self):
        pack = self.repo / 'package'
        pack.mkdir()
        (pack / 'LICENSE-tailscale.txt').write_text('Tailscale', encoding='ascii')
        self.assertEqual(self.check('--package-dir', 'package').returncode, 0)
        (pack / 'extra.dll').write_bytes(b'\x00' + PRIVATE_FLAG.encode())
        result = self.check('--package-dir', 'package')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn('extra.dll: private command-line flag', result.stderr)


if __name__ == '__main__':
    unittest.main()
