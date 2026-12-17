"""The cross-signing tool must be pinned and verified before installation."""
import hashlib
import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('install_rcodesign', Path(__file__).with_name('install-rcodesign.py'))
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)


class SigningToolTests(unittest.TestCase):
    def package(self):
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode='w:gz') as archive:
            info = tarfile.TarInfo('release/rcodesign')
            info.size = 4
            archive.addfile(info, io.BytesIO(b'tool'))
        return data.getvalue()

    def test_installs_only_the_verified_executable_for_both_linux_architectures(self):
        data = self.package()
        for machine in ('x86_64', 'aarch64'):
            with tempfile.TemporaryDirectory() as directory, \
                 patch.object(installer.platform, 'machine', return_value=machine), \
                 patch.object(installer.platform, 'system', return_value='Linux'), \
                 patch.object(installer, 'urlopen', side_effect=[io.BytesIO(hashlib.sha256(data).hexdigest().encode()), io.BytesIO(data)]) as opened:
                installer.install(directory)
                binary = Path(directory) / 'rcodesign'
                self.assertEqual(binary.read_bytes(), b'tool')
                self.assertTrue(binary.stat().st_mode & 0o111)
                self.assertIn(f'{machine}-unknown-linux-musl', opened.call_args.args[0])

    def test_checksum_mismatch_never_installs_a_binary(self):
        with tempfile.TemporaryDirectory() as directory, \
             patch.object(installer, 'urlopen', side_effect=[io.BytesIO(b'0' * 64), io.BytesIO(self.package())]):
            with self.assertRaisesRegex(RuntimeError, 'checksum mismatch'):
                installer.install(directory)
            self.assertFalse((Path(directory) / 'rcodesign').exists())

    def test_existing_unpinned_version_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory, \
             patch.object(installer.subprocess, 'check_output', return_value='rcodesign other'), \
             patch.object(installer, 'urlopen') as opened:
            (Path(directory) / 'rcodesign').write_bytes(b'tool')
            with self.assertRaisesRegex(RuntimeError, 'pinned version'):
                installer.install(directory)
            opened.assert_not_called()

    def test_existing_pinned_version_does_not_download_again(self):
        with tempfile.TemporaryDirectory() as directory, \
             patch.object(installer.subprocess, 'check_output', return_value=f'apple-codesign {installer.VERSION}'), \
             patch.object(installer, 'urlopen') as opened:
            (Path(directory) / 'rcodesign').write_bytes(b'tool')
            installer.install(directory)
            opened.assert_not_called()


if __name__ == '__main__':
    unittest.main()
