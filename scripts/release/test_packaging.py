"""Release safety checks, independent of the host's available CPU architectures."""
import hashlib
from contextlib import redirect_stderr
from io import StringIO
import shutil
import json
import plistlib
from addon_release import package_addons, manifests, assets as addon_files, index_name
from pathlib import Path
import subprocess
import tarfile
import tempfile
import tomllib
import unittest
from unittest import mock

from package import MACOS_TARGETS, RELEASE_TARGETS, asset_name, package_linux, package_macos, verify_binary
import importlib.util

spec = importlib.util.spec_from_file_location("install_addons", Path(__file__).with_name("install-addons.py"))
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)


class PackagingTests(unittest.TestCase):
    def test_adhoc_verification_accepts_only_the_pinned_tools_missing_cms_diagnostic(self):
        from package import verify_adhoc
        expected = 'CMS error: missing further values (at position 0)'
        for output, status, accepted in ((expected, 1, True), (expected + '\ncode digest mismatch', 1, False),
                                         ('Mach-O signature data not found', 1, False),
                                         (expected, 2, False), (None, 1, False)):
            error = subprocess.CalledProcessError(status, ['rcodesign'], output=output)
            with mock.patch('package.run', side_effect=error), redirect_stderr(StringIO()):
                if accepted:
                    verify_adhoc(Path('binary'))
                else:
                    with self.assertRaises(subprocess.CalledProcessError):
                        verify_adhoc(Path('binary'))

    def test_asset_names_keep_tags_with_slashes_in_a_single_filename(self):
        for target in RELEASE_TARGETS + MACOS_TARGETS:
            name = asset_name('release/v1.2.3', target)
            self.assertEqual(Path(name).name, name)
            self.assertTrue(name.startswith('focus-editor-release-v1.2.3-'))

    def test_extracted_release_is_installed_by_the_editor(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "extracted"
            source.mkdir()
            (source / "addon.toml").write_text("id='github'\n")
            destination = root / "app"
            with mock.patch.object(subprocess, "run") as command:
                self.assertEqual(installer.install(source, destination, ["other"]), [])
                command.assert_not_called()
                self.assertEqual(installer.install(source, destination, ["github"]), [destination / "addons/github"])
            command.assert_called_once_with(
                ["focus-editor", "--install-addon-directory", str(source), str(destination)], check=True
            )

    def test_darwin_binaries_are_statically_checked_without_execution(self):
        for target, architecture in zip(MACOS_TARGETS, ('x86_64', 'arm64')):
            description = f'Mach-O 64-bit executable {architecture}'
            libraries = 'binary:\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)'
            headers = 'Load command 1\n cmd LC_BUILD_VERSION\n minos 11.0\n sdk 13.3'
            with mock.patch('package.macos_tool', side_effect=lambda name: name), \
                 mock.patch('package.sys.platform', 'linux'):
                with mock.patch('package.run', side_effect=[description, architecture, libraries, headers]) as command:
                    verify_binary(Path('binary'), target, expected_version='1.2.3')
                    self.assertFalse(any(call.args[0] == 'binary' for call in command.call_args_list))
                for invalid in ('arm64' if architecture == 'x86_64' else 'x86_64', 'x86_64 arm64'):
                    with mock.patch('package.run', side_effect=[description, invalid]):
                        with self.assertRaisesRegex(RuntimeError, 'thin'):
                            verify_binary(Path('binary'), target)
                for dependency in ('/opt/homebrew/lib/foreign.dylib', '/usr/local/lib/foreign.dylib'):
                    with mock.patch('package.run', side_effect=[description, architecture, f'binary:\n\t{dependency}']):
                        with self.assertRaisesRegex(RuntimeError, 'Unbundled'):
                            verify_binary(Path('binary'), target)
                for invalid in ('', headers.replace('11.0', '12.0')):
                    with mock.patch('package.run', side_effect=[description, architecture, libraries, invalid]):
                        with self.assertRaisesRegex(RuntimeError, 'deployment target'):
                            verify_binary(Path('binary'), target)

    def test_linux_archive_keeps_executable_permissions_and_excludes_other_data(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            binary = root / "built-binary"
            binary.write_bytes(b"fixture executable")
            binary.chmod(0o755)
            server = root / "focus-editor-server"
            server.write_bytes(b"fixture server executable")
            server.chmod(0o755)
            stage = root / "stage"
            stage.mkdir()
            (stage / "auth.json").write_text("must not ship")
            output = root / "release.tar.gz"
            package_linux(binary, output, stage)
            with tarfile.open(output) as archive:
                self.assertEqual(set(archive.getnames()), {"focus-editor", "focus-editor-server", "INSTALL.txt", "LICENSE", "THIRD_PARTY_NOTICES.txt"})
                self.assertEqual(archive.extractfile("LICENSE").read(), Path("LICENSE").read_bytes())
                self.assertTrue(archive.getmember("focus-editor").mode & 0o111)
                self.assertTrue(archive.getmember("focus-editor-server").mode & 0o111)
                self.assertEqual(archive.extractfile("focus-editor-server").read(), server.read_bytes())
                self.assertEqual(archive.extractfile("focus-editor").read(), binary.read_bytes())

    def test_macos_archive_contains_signed_app_without_executing_darwin_binaries(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for name in ('focus-editor', 'focus-editor-server'):
                binary = root / name
                binary.write_bytes(name.encode())
                binary.chmod(0o755)
            stage = root / 'stage'
            stage.mkdir()
            output = root / 'release.tar.gz'

            def run(*args, **kwargs):
                if args[:2] == ('cargo', 'metadata'):
                    return json.dumps({'packages': [{'name': 'focus-editor', 'version': '1.2.3'}]})
                if args[:2] == ('rcodesign', 'sign'):
                    contents = Path(args[2]) / 'Contents'
                    signature = contents / '_CodeSignature'
                    signature.mkdir()
                    seals = {f'Resources/{name}': {'hash2': hashlib.sha256((contents / 'Resources' / name).read_bytes()).digest()}
                             for name in ('LICENSE', 'THIRD_PARTY_NOTICES.txt')}
                    (signature / 'CodeResources').write_bytes(plistlib.dumps({'files2': seals}))
                elif args[:2] != ('rcodesign', 'verify'):
                    raise AssertionError(f'Unexpected command: {args}')
                return ''

            with mock.patch('package.run', side_effect=run) as commands, \
                 mock.patch('package.verify_binary') as inspect:
                package_macos(root / 'focus-editor', output, stage, 'aarch64-apple-darwin')
            self.assertEqual(inspect.call_count, 4)
            self.assertEqual(sum(call.args[:2] == ('rcodesign', 'verify') for call in commands.call_args_list), 4)
            with tarfile.open(output) as archive:
                files = {member.name for member in archive if member.isfile()}
                self.assertEqual(files, {
                    'INSTALL.txt', 'LICENSE', 'THIRD_PARTY_NOTICES.txt',
                    'Focus Editor.app/Contents/Info.plist',
                    'Focus Editor.app/Contents/MacOS/focus-editor',
                    'Focus Editor.app/Contents/MacOS/focus-editor-server',
                    'Focus Editor.app/Contents/Resources/LICENSE',
                    'Focus Editor.app/Contents/Resources/THIRD_PARTY_NOTICES.txt',
                    'Focus Editor.app/Contents/_CodeSignature/CodeResources',
                })
                self.assertTrue(all(member.isfile() or member.isdir() for member in archive.getmembers()))
            with mock.patch('package.verify_binary'), mock.patch('package.run', side_effect=run):
                from package import verify_macos_bundle
                app = stage / 'Focus Editor.app'
                (app / 'Contents/Resources/LICENSE').write_text('tampered')
                with self.assertRaisesRegex(RuntimeError, 'seal mismatch'):
                    verify_macos_bundle(app, '1.2.3', 'aarch64-apple-darwin')

    def test_collection_only_delegates_selected_addons(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for name in ("first", "second"):
                source = root / "payload" / name
                source.mkdir(parents=True)
                (source / "addon.toml").write_text(f"id='{name}'\n")
            with mock.patch.object(subprocess, "run") as command:
                self.assertEqual(installer.install(root / "payload", root / "app", ["first"]), [root / "app/addons/first"])
            command.assert_called_once_with(
                ["focus-editor", "--install-addon-directory", str(root / "payload/first"), str(root / "app")], check=True
            )

    def test_foreign_addon_metadata_uses_the_host_inspector(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            definition = root / 'addons/fixture'
            source = root / 'build/addons/fixture'
            definition.mkdir(parents=True)
            source.mkdir(parents=True)
            text = ("category='Test'\nid='fixture'\nname='Fixture'\nversion='1.0.0'\n"
                    "protocol=1\nexecutable='program'\nicon='icon.png'\n"
                    "editor_version_req='>=0.7.6, <0.8.0'\n")
            (root / 'Cargo.toml').write_text("[package]\nversion='0.8.0'\n")
            (definition / 'addon.toml').write_text(text)
            (source / 'addon.toml').write_text(text + "target='aarch64-apple-darwin'\n")
            for name in ('program', 'icon.png', 'LICENSE', 'THIRD_PARTY_NOTICES.txt'):
                (source / name).write_bytes(b'foreign binary or asset')
            info = {'schema': 1, 'manifest': tomllib.loads((source / 'addon.toml').read_text())}
            inspector = root / 'host-inspector'
            with mock.patch.object(subprocess, 'check_output', return_value=json.dumps(info)) as command:
                package_addons(root / 'build', root / 'dist', 'addon_fixture_1.0.0',
                               'aarch64-apple-darwin', root, ['fixture'], inspector=inspector)
                command.assert_called_once_with([str(inspector), str(source / 'program')], timeout=10)

    def test_embedded_release_omits_toml_and_installer_inspects_it_with_editor(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "Cargo.toml").write_text("[package]\nversion='0.7.6'\n")
            definition = root / "addons" / "fixture"
            stage = root / "build" / "addons" / "fixture"
            definition.mkdir(parents=True)
            stage.mkdir(parents=True)
            text = ("category='Test'\nid='fixture'\nname='Fixture'\nversion='1.0.0'\n"
                    "protocol=1\nexecutable='program'\nicon='icon.png'\n"
                    "editor_version_req='>=0.7.6, <0.8.0'\n")
            (definition / "addon.toml").write_text(text)
            target = RELEASE_TARGETS[0]
            text += f"target='{target}'\n"
            (stage / "addon.toml").write_text(text)
            for name in ("program", "icon.png", "LICENSE", "THIRD_PARTY_NOTICES.txt"):
                (stage / name).write_bytes(b"fixture")
            (stage / "program").write_bytes(b"\x7fELFfixture")
            (stage / "program").chmod(0o755)
            manifest = tomllib.loads(text)
            info = {"schema": 1, "manifest": manifest}
            output = root / "dist"
            with mock.patch.object(subprocess, "check_output", return_value=json.dumps(info)) as probe:
                catalog = package_addons(root / "build", output, "addon_fixture_1.0.0", target, root, ["fixture"])
            probe.assert_called_once_with([str(stage / "program"), "--info"], timeout=10)
            package = catalog["packages"][0]
            extracted = root / "extracted"
            with tarfile.open(output / package["archive"]) as archive:
                self.assertEqual(set(archive.getnames()), {"program", "icon.png", "LICENSE", "THIRD_PARTY_NOTICES.txt"})
                archive.extractall(extracted, filter="data")
            with (mock.patch.object(subprocess, "check_output", return_value=json.dumps(manifest)) as inspect,
                  mock.patch.object(subprocess, "run") as command):
                self.assertEqual(installer.install(extracted, root / "app"), [root / "app/addons/fixture"])
            inspect.assert_called_once_with(["focus-editor", "--addon-info", str(extracted)], text=True)
            command.assert_called_once_with(
                ["focus-editor", "--install-addon-directory", str(extracted), str(root / "app")], check=True
            )

            info["manifest"]["version"] = "2.0.0"
            with mock.patch.object(subprocess, "check_output", return_value=json.dumps(info)):
                with self.assertRaisesRegex(ValueError, "does not match"):
                    package_addons(root / "build", output, "addon_fixture_1.0.0", target, root, ["fixture"])

    def test_multiple_addons_are_discovered_packaged_and_indexed(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "Cargo.toml").write_text("[package]\nversion='1.0.0'\n")
            build = root / "build"
            for name in ("first", "second"):
                definition = root / "addons" / name
                definition.mkdir(parents=True)
                text = f"category='Test'\nid='{name}'\nname='{name}'\nversion='1.0.0'\nprotocol=1\nexecutable='program'\nicon='icon.png'\n"
                (definition / "addon.toml").write_text(text)
                stage = build / "addons" / name
                stage.mkdir(parents=True)
                (stage / "addon.toml").write_text("target='x86_64-unknown-linux-gnu'\n" + text)
                for asset in ("program", "icon.png", "LICENSE", "THIRD_PARTY_NOTICES.txt"):
                    (stage / asset).write_bytes(b"fixture")
                (stage / "state.json").write_text("must not ship")
            output = root / "dist"
            catalog = package_addons(build, output, "v1", RELEASE_TARGETS[0], root)
            self.assertEqual({p["id"] for p in catalog["packages"]}, {"first", "second"})
            for package in catalog["packages"]:
                path = output / package["archive"]
                self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), package["sha256"])
                with tarfile.open(path) as archive:
                    self.assertNotIn("state.json", archive.getnames())
                    self.assertIn("addon.toml", archive.getnames())
            self.assertTrue((output / index_name(RELEASE_TARGETS[0])).is_file())


if __name__ == "__main__":
    unittest.main()
