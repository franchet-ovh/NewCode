"""Release versions stay consistent without dependency resolution."""
from pathlib import Path
import shutil
import tempfile
import tomllib
import unittest
from unittest import mock

from prepare_version import editor_version_files, release_version, validate_versions
from package import verify_binary

ROOT = Path(__file__).resolve().parents[2]


class VersionTests(unittest.TestCase):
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
