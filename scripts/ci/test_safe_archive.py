"""Build archive extraction rejects links, traversal, and unsafe permissions."""
import io
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from safe_archive import extract


class ArchiveTests(unittest.TestCase):
    def archive(self, members):
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode='w') as archive:
            for name, kind in members:
                member = tarfile.TarInfo(name)
                member.type = kind
                member.mode = 0o6777
                member.linkname = '../outside'
                member.size = 4 if kind == tarfile.REGTYPE else 0
                archive.addfile(member, io.BytesIO(b'data') if member.isfile() else None)
        data.seek(0)
        return tarfile.open(fileobj=data)

    def test_extracts_regular_payload_with_executable_bits_without_unsafe_modes(self):
        with tempfile.TemporaryDirectory() as directory, \
             self.archive([('toolchain', tarfile.DIRTYPE), ('toolchain/tool', tarfile.REGTYPE)]) as archive:
            extract(archive, directory)
            binary = Path(directory) / 'toolchain/tool'
            self.assertEqual(binary.read_bytes(), b'data')
            self.assertEqual(binary.stat().st_mode & 0o7777, 0o755)

    def test_rejects_traversal_duplicates_links_and_special_files(self):
        for members in ([('../outside', tarfile.REGTYPE)], [('/outside', tarfile.REGTYPE)],
                        [('tool', tarfile.SYMTYPE)], [('tool', tarfile.LNKTYPE)],
                        [('tool', tarfile.FIFOTYPE)], [('tool', tarfile.REGTYPE)] * 2):
            with self.subTest(members=members), tempfile.TemporaryDirectory() as directory, self.archive(members) as archive:
                with self.assertRaises((tarfile.ExtractError, FileExistsError)):
                    extract(archive, directory)

    def test_rejects_preexisting_symlinks_outside_the_destination(self):
        with tempfile.TemporaryDirectory() as directory, tempfile.TemporaryDirectory() as outside, \
             self.archive([('link/tool', tarfile.REGTYPE)]) as archive:
            (Path(directory) / 'link').symlink_to(outside, target_is_directory=True)
            with self.assertRaises(tarfile.ExtractError):
                extract(archive, directory)
            self.assertFalse((Path(outside) / 'tool').exists())


if __name__ == '__main__':
    unittest.main()
