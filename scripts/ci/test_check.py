"""Cross-build checks must never execute Darwin tests on a Linux host."""
import unittest

from check import phases


class CheckTests(unittest.TestCase):
    def test_linux_tests_execute_but_darwin_tests_only_compile(self):
        for target in ('x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-musl',
                       'x86_64-apple-darwin', 'aarch64-apple-darwin'):
            with self.subTest(target=target):
                checks = phases('editor', target, build_release=True)
                tests = [command for _, _, command in checks if command[:2] == ['cargo', 'test']]
                self.assertEqual(len(tests), 1 if target.endswith('darwin') else 2)
                self.assertIn('--no-run', tests[0])
                self.assertTrue(all(target in command for command in tests))
                if target.endswith('darwin'):
                    self.assertIn('compile-only', checks[2][0])

    def test_host_smoke_setup_can_skip_tests_and_release_builds(self):
        self.assertEqual([name for name, _, _ in phases('editor', 'x86_64-unknown-linux-gnu', False, False)],
                         ['Formatting', 'Clippy'])

    def test_addon_release_still_uses_manifest_driven_staging(self):
        command = phases('codex', 'aarch64-apple-darwin', build_release=True)[-1][2]
        self.assertEqual(command[-5:], ['--release', '--target', 'aarch64-apple-darwin', '--addon', 'codex'])


if __name__ == '__main__':
    unittest.main()
