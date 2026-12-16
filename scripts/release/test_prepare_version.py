"""Release versions stay consistent without dependency resolution."""
from pathlib import Path
import shutil
import tempfile
import tomllib
import unittest
from unittest import mock

from addon_release import next_version
from prepare_version import cargo_version_files, editor_version_files, release_version, validate_versions
from package import verify_binary

ROOT = Path(__file__).resolve().parents[2]


class VersionTests(unittest.TestCase):
    def test_shared_version_update_preserves_dependencies_and_rejects_ambiguous_local_packages(self):
        project = '[package]\nname="fixture"\nversion="1.0.0"\n[dependencies]\nother="1.0"\n'
        local = '[[package]]\nname="fixture"\nversion="1.0.0"\n'
        registry = local + 'source="registry+https://example.test/index"\n'
        other = '[[package]]\nname="other"\nversion="1.0.0"\n'
        result = cargo_version_files(project, 'version=4\n' + local + registry + other, '1.1.0')
        self.assertEqual(tomllib.loads(result['Cargo.toml'])['dependencies'], {'other': '1.0'})
        self.assertEqual([p['version'] for p in tomllib.loads(result['Cargo.lock'])['package']],
                         ['1.1.0', '1.0.0', '1.0.0'])
        for lock in (registry + other, local + local):
            with self.assertRaisesRegex(ValueError, 'Expected one local package'):
                cargo_version_files(project, lock, '1.1.0')

    def test_tags(self):
        for tag in ("1.2.3", "v1.2.3", "v1.2.3-rc.1+build.2"):
            self.assertEqual(release_version(tag), tag.removeprefix("v"))
        for tag in ("", "latest", "v1", "1.2.03", "1.2.3-01", "1.2.3\n", "v18446744073709551616.0.0"):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                release_version(tag)

    def test_version_pr_contents_do_not_edit_sources_or_resolve_dependencies(self):
        project = (ROOT / 'Cargo.toml').read_text()
        lock = (ROOT / 'Cargo.lock').read_text()
        result = editor_version_files(project, lock, 'v2.3.4')
        self.assertEqual(set(result), {'Cargo.toml', 'Cargo.lock'})
        self.assertEqual(tomllib.loads(result['Cargo.toml'])['package']['version'], '2.3.4')
        old = tomllib.loads(lock)['package']
        for package in old:
            if package['name'] == 'focus-editor' and 'source' not in package:
                package['version'] = '2.3.4'
        self.assertEqual(old, tomllib.loads(result['Cargo.lock'])['package'])
        self.assertEqual((ROOT / 'Cargo.toml').read_text(), project)
        self.assertEqual((ROOT / 'Cargo.lock').read_text(), lock)
        with self.assertRaises(ValueError):
            editor_version_files(project, lock, 'bad')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root/'Cargo.toml').write_text(result['Cargo.toml'])
            self.assertEqual(validate_versions('v2.3.4', root), '2.3.4')
            with self.assertRaises(ValueError):
                validate_versions('v2.3.5', root)

    def test_binary_version_must_match(self):
        for actual in ("focus-addon-github 2.3.4", "focus-addon-github 0.1.0"):
            with mock.patch("package.run", side_effect=["ELF x86-64", "statically linked", actual]):
                if actual.endswith("2.3.4"):
                    verify_binary(Path("binary"), "x86_64-unknown-linux-gnu", "focus-addon-github", "2.3.4")
                else:
                    with self.assertRaisesRegex(RuntimeError, "version"):
                        verify_binary(Path("binary"), "x86_64-unknown-linux-gnu", "focus-addon-github", "2.3.4")


class AddonVersionTests(unittest.TestCase):
    def test_versions(self):
        self.assertEqual(next_version('0.4.8', []), '0.4.9')
        self.assertEqual(next_version('0.4.8', ['0.4.9', '0.5.2']), '0.5.3')
        self.assertEqual(next_version('0.6.0', ['0.5.2']), '0.6.1')
        self.assertEqual(next_version('0.4.8', ['0.4.9'], '1.0.0'), '1.0.0')
        for invalid in ['0.4.8', '0.4.9', '1.0.0-1', '1.0.0+build', '01.0.0']:
            with self.assertRaises(ValueError):
                next_version('0.4.8', ['0.4.9'], invalid)
