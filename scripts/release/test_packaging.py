"""Release safety checks, independent of the host's available CPU architectures."""
import hashlib
import shutil
import json
from addon_release import package_addons, manifests, assets as addon_files, index_name
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from unittest import mock
import fcntl

from package import MACOS_TARGETS, RELEASE_TARGETS, asset_name, package_linux, verify_binary
import importlib.util

spec = importlib.util.spec_from_file_location("install_addons", Path(__file__).with_name("install-addons.py"))
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)


class PackagingTests(unittest.TestCase):
    def test_extracted_release_installs_manifest_and_assets_from_source_root(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "extracted-release-linux-amd64"
            source.mkdir()
            manifest = "id='github'\nprotocol=1\nexecutable='program'\nicon='icon.png'\n"
            (source / "addon.toml").write_text(manifest)
            (source / "program").write_bytes(b"executable")
            (source / "program").chmod(0o755)
            (source / "icon.png").write_bytes(b"icon")
            destination = root / "app"
            self.assertEqual(installer.install(source, destination, ["other"]), [])
            target = destination / "addons/github"
            self.assertEqual(installer.install(source, destination, ["github"]), [target])
            self.assertEqual((target / "addon.toml").read_text(), manifest)
            self.assertEqual((target / "program").read_bytes(), b"executable")
            self.assertEqual((target / "icon.png").read_bytes(), b"icon")
            self.assertTrue((target / "program").stat().st_mode & 0o111)

    def test_macos_binaries_require_the_selected_native_architecture(self):
        for target, architecture in zip(MACOS_TARGETS, ("x86_64", "arm64")):
            with self.subTest(target=target):
                description = f"Mach-O 64-bit executable {architecture}"
                libraries = "binary:\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)"
                with mock.patch("package.run", side_effect=[description, architecture, libraries, "focus-editor 1.2.3"]):
                    verify_binary(Path("binary"), target, expected_version="1.2.3")
                for invalid in ("arm64" if architecture == "x86_64" else "x86_64", "x86_64 arm64"):
                    with mock.patch("package.run", side_effect=[description, invalid]):
                        with self.assertRaisesRegex(RuntimeError, "native"):
                            verify_binary(Path("binary"), target)
                with mock.patch("package.run", return_value="Mach-O executable wrong-cpu"):
                    with self.assertRaisesRegex(RuntimeError, "architecture"):
                        verify_binary(Path("binary"), target)
                for dependency in ("/opt/homebrew/lib/foreign.dylib", "/usr/local/lib/foreign.dylib"):
                    with mock.patch("package.run", side_effect=[description, architecture, f"binary:\n\t{dependency}"]):
                        with self.assertRaisesRegex(RuntimeError, "Unbundled"):
                            verify_binary(Path("binary"), target)

    def test_macos_checksums_require_both_architectures_and_use_a_separate_manifest(self):
        script = Path(__file__).with_name("checksums.py").resolve()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            names = [asset_name("v1.2.3", target) for target in MACOS_TARGETS]
            self.assertEqual(set(names), {"focus-editor-v1.2.3-macos-amd64.dmg", "focus-editor-v1.2.3-macos-arm64.dmg"})
            for name in names:
                (root / name).write_bytes(name.encode())

            def generate():
                return subprocess.run([sys.executable, str(script), str(root), "v1.2.3", "--platform", "macos"],
                                      capture_output=True, text=True)

            self.assertEqual(generate().returncode, 0)
            manifest = (root / "SHA256SUMS-macos").read_text()
            self.assertFalse((root / "SHA256SUMS").exists())
            for name in names:
                digest = hashlib.sha256((root / name).read_bytes()).hexdigest()
                self.assertIn(f"{digest}  {name}\n", manifest)
            self.assertEqual(generate().returncode, 0)
            for index, name in enumerate(names):
                asset = root / name
                data = asset.read_bytes()
                asset.unlink()
                self.assertNotEqual(generate().returncode, 0)
                asset.write_bytes(b"")
                self.assertNotEqual(generate().returncode, 0)
                asset.unlink()
                asset.symlink_to(root / names[1 - index])
                self.assertNotEqual(generate().returncode, 0)
                asset.unlink()
                asset.write_bytes(data)
            (root / asset_name("v1.2.3", RELEASE_TARGETS[0])).write_bytes(b"unexpected Linux archive")
            self.assertNotEqual(generate().returncode, 0)
            self.assertEqual((root / "SHA256SUMS-macos").read_text(), manifest)

    def test_normal_release_requires_four_assets_and_writes_platform_checksums(self):
        from checksums import generate
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            names = [asset_name('v1.2.3', target) for target in RELEASE_TARGETS + MACOS_TARGETS]
            for name in names:
                (root / name).write_bytes(name.encode())
            generate(root, 'v1.2.3', platform='all')
            for targets, manifest in ((RELEASE_TARGETS, 'SHA256SUMS'), (MACOS_TARGETS, 'SHA256SUMS-macos')):
                self.assertEqual((root / manifest).read_text(), ''.join(
                    f'{hashlib.sha256(name.encode()).hexdigest()}  {name}\n'
                    for name in sorted(asset_name('v1.2.3', target) for target in targets)))
            generate(root, 'v1.2.3', platform='all')
            before = {name: (root / name).read_bytes() for name in ('SHA256SUMS', 'SHA256SUMS-macos')}
            for name in names:
                asset = root / name
                asset.unlink()
                with self.assertRaises(RuntimeError):
                    generate(root, 'v1.2.3', platform='all')
                asset.write_bytes(b'')
                with self.assertRaises(RuntimeError):
                    generate(root, 'v1.2.3', platform='all')
                asset.unlink()
                asset.symlink_to(root / names[(names.index(name) + 1) % len(names)])
                with self.assertRaises(RuntimeError):
                    generate(root, 'v1.2.3', platform='all')
                asset.unlink()
                asset.write_bytes(name.encode())
            (root / 'unexpected').write_text('extra')
            with self.assertRaises(RuntimeError):
                generate(root, 'v1.2.3', platform='all')
            self.assertEqual(before, {name: (root / name).read_bytes() for name in before})

    def test_macos_addon_installer_selects_matching_native_package(self):
        for architecture, target in zip(('x86_64', 'arm64'), MACOS_TARGETS):
            with tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                source = root / 'payload'
                source.mkdir()
                (source / 'addon.toml').write_text(f'id="fixture"\nprotocol=1\nexecutable="program"\nicon="icon.png"\ntarget="{target}"\n')
                (source / 'program').write_text('executable')
                (source / 'icon.png').write_text('icon')
                with mock.patch.object(installer.platform, 'system', return_value='Darwin'), mock.patch.object(installer.platform, 'machine', return_value=architecture):
                    self.assertEqual(installer.install(source, root / 'app'), [root / 'app/addons/fixture'])
                with mock.patch.object(installer.platform, 'system', return_value='Darwin'), mock.patch.object(installer.platform, 'machine', return_value='arm64' if architecture == 'x86_64' else 'x86_64'):
                    with self.assertRaisesRegex(ValueError, 'different platform'):
                        installer.install(source, root / 'app')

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

    def test_addon_installer_places_assets_beside_logs_and_preserves_state(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "payload/github"
            source.mkdir(parents=True)
            (source / "addon.toml").write_text("id='github'\nprotocol=1\nexecutable='program'\nicon='icon.png'\n")
            (source / "program").write_bytes(b"executable")
            (source / "program").chmod(0o755)
            (source / "icon.png").write_bytes(b"icon")
            destination = root / "app"
            (destination / "logs").mkdir(parents=True)
            state = destination / "workspaces/project/addon-data/github/state.json"
            state.parent.mkdir(parents=True)
            state.write_text("keep non-secret state")
            installer.install(source.parent, destination)
            self.assertEqual(state.read_text(), "keep non-secret state")
            self.assertFalse((destination / "addon-data").exists())
            self.assertEqual((destination / "addons/github/program").read_bytes(), b"executable")
            self.assertTrue((destination / "addons/github/program").stat().st_mode & 0o111)
            (source / "addon.toml").write_text("id='github'\nprotocol=1\nexecutable='../escape'\nicon='icon.png'\n")
            with self.assertRaises(ValueError):
                installer.install(source.parent, destination)

    def test_installing_one_addon_does_not_install_other_staged_addons(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for name in ("first", "second"):
                source = root / "payload" / name
                source.mkdir(parents=True)
                (source / "addon.toml").write_text(f"id='{name}'\nprotocol=1\nexecutable='program'\nicon='icon.png'\n")
                (source / "program").write_bytes(b"executable")
                (source / "icon.png").write_bytes(b"icon")
            installer.install(root / "payload", root / "app", ["first"])
            self.assertTrue((root / "app/addons/first/program").exists())
            self.assertFalse((root / "app/addons/second").exists())

    def test_checksums_require_both_linux_targets_and_reject_macos_assets(self):
        script = Path(__file__).with_name("checksums.py").resolve()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            # A release tag containing '/' must still produce safe single filenames.
            names = [asset_name("release/v1.2.3", target) for target in RELEASE_TARGETS]
            self.assertEqual(set(names), {
                "focus-editor-release-v1.2.3-linux-amd64.tar.gz",
                "focus-editor-release-v1.2.3-linux-arm64.tar.gz",
            })
            for name in names:
                self.assertEqual(Path(name).name, name)
                (root / name).write_bytes(name.encode())

            def generate():
                return subprocess.run([sys.executable, str(script), str(root), "release/v1.2.3"],
                                      capture_output=True, text=True)

            self.assertEqual(generate().returncode, 0)
            manifest = (root / "SHA256SUMS").read_text()
            for name in names:
                digest = hashlib.sha256((root / name).read_bytes()).hexdigest()
                self.assertIn(f"{digest}  {name}\n", manifest)
            # Rerunning is safe, but partial builds must not replace a valid manifest.
            self.assertEqual(generate().returncode, 0)
            (root / names[0]).unlink()
            self.assertNotEqual(generate().returncode, 0)
            self.assertEqual((root / "SHA256SUMS").read_text(), manifest)
            (root / names[0]).write_bytes(b"replacement")
            (root / asset_name("release/v1.2.3", "aarch64-apple-darwin")).write_bytes(b"excluded macOS asset")
            self.assertNotEqual(generate().returncode, 0)

    def test_installer_refuses_live_addons_and_rolls_back_failed_replacements(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "payload/fixture"
            source.mkdir(parents=True)
            (source / "addon.toml").write_text("category='Test'\nid='fixture'\nprotocol=1\nexecutable='program'\nicon='icon.png'\n")
            (source / "program").write_bytes(b"old executable")
            (source / "icon.png").write_bytes(b"icon")
            destination = root / "app"
            installer.install(source.parent, destination)
            (source / "program").write_bytes(b"new executable")
            with (destination / "addons/.locks/fixture.lock").open("a+") as lock:
                fcntl.flock(lock, fcntl.LOCK_SH)
                with self.assertRaises(BlockingIOError):
                    installer.install(source.parent, destination)
            receipt = destination / "addon-receipts/fixture.json"
            previous_receipt = receipt.read_bytes()
            replace = installer.os.replace

            def fail_receipt(source, target):
                if Path(target) == receipt:
                    raise OSError("simulated receipt failure")
                return replace(source, target)

            with mock.patch.object(installer.os, "replace", side_effect=fail_receipt):
                with self.assertRaisesRegex(OSError, "simulated"):
                    installer.install(source.parent, destination)
            self.assertEqual((destination / "addons/fixture/program").read_bytes(), b"old executable")
            self.assertEqual(receipt.read_bytes(), previous_receipt)
            self.assertFalse((destination / "addons/.transactions/fixture.json").exists())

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
                  mock.patch.object(installer.platform, "system", return_value="Linux"),
                  mock.patch.object(installer.platform, "machine", return_value="x86_64")):
                self.assertEqual(installer.install(extracted, root / "app"), [root / "app/addons/fixture"])
            inspect.assert_called_once_with(["focus-editor", "--addon-info", str(extracted)], text=True)
            self.assertFalse((root / "app/addons/fixture/addon.toml").exists())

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
