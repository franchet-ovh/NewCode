#!/usr/bin/env python3
"""Package Linux and cross-built Darwin releases without workspace data."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from prepare_version import validate_versions
from addon_release import TARGETS, RELEASE_TARGETS, MACOS_TARGETS, safe_tag

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from safe_archive import extract


def asset_name(tag, target):
    # Git tags may contain slashes; asset names must be single safe filenames.
    tag = safe_tag(tag)
    platform, extension = TARGETS[target]
    return f"focus-editor-{tag}-{platform}{extension}"


def run(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs).strip()


def macos_tool(name):
    for candidate in (f'llvm-{name}', name):
        if executable := shutil.which(candidate):
            return executable
    for executable in sorted(Path('/usr/local/osxcross/target/bin').glob(f'*-{name}')):
        if executable.is_file() and os.access(executable, os.X_OK):
            return str(executable)
    raise RuntimeError(f'Missing Mach-O inspection tool: {name}')


def macos_minimum(headers):
    versions = []
    for command in headers.split('Load command'):
        if re.search(r'\bcmd LC_BUILD_VERSION\b', command):
            match = re.search(r'\bminos (\d+(?:\.\d+)*)', command)
        elif re.search(r'\bcmd LC_VERSION_MIN_MACOSX\b', command):
            match = re.search(r'\bversion (\d+(?:\.\d+)*)', command)
        else:
            continue
        if match:
            versions.append(tuple(map(int, match[1].split('.'))))
    if not versions:
        raise RuntimeError('Missing macOS deployment target in Mach-O executable')
    return max(versions)


def verify_adhoc(binary):
    try:
        run('rcodesign', 'verify', str(binary), stderr=subprocess.PIPE)
    except subprocess.CalledProcessError as error:
        # Pinned rcodesign 0.29.0 checks code pages and internal slots even when
        # its CMS parser reports this error for a certificate-free signature.
        # Accept ONLY that one expected diagnostic, never additional problems.
        # https://github.com/indygreg/apple-platform-rs/blob/apple-codesign/0.29.0/apple-codesign/src/verify.rs
        if error.returncode != 1 or (error.output or '').strip() != 'CMS error: missing further values (at position 0)':
            print(error.output or '', file=sys.stderr)
            if error.stderr:
                print(error.stderr, file=sys.stderr)
            raise


def verify_binary(binary, target, name="focus-editor", expected_version=None):
    description = run("file", "-b", str(binary))
    print(description)
    architecture = {
        "x86_64-unknown-linux-gnu": "x86-64",
        "x86_64-unknown-linux-musl": "x86-64",
        "aarch64-unknown-linux-musl": "aarch64",
        "aarch64-unknown-linux-gnu": "aarch64",
        "x86_64-apple-darwin": "x86_64",
        "aarch64-apple-darwin": "arm64",
    }[target]
    if architecture not in description:
        raise RuntimeError(f"Wrong executable architecture: expected {architecture}")
    if target.endswith("linux-gnu"):
        libraries = run("ldd", str(binary))
        print(libraries)
        if "libghostty-vt.so" in libraries:
            raise RuntimeError("Ghostty must be statically linked in release binaries")
        if "not found" in libraries:
            raise RuntimeError("Unresolved Linux shared libraries")
    elif target.endswith("linux-musl"):
        if "INTERP" in run("readelf", "-l", str(binary)) or "(NEEDED)" in run("readelf", "-d", str(binary)):
            raise RuntimeError("Container addon must be statically linked")
    else:
        if run(macos_tool('lipo'), "-archs", str(binary)) != architecture:
            raise RuntimeError(f"Expected a thin {architecture} Mach-O executable")
        libraries = run(macos_tool('otool'), "-L", str(binary))
        print(libraries)
        # No runner-local Homebrew or build-directory dependencies may ship.
        for line in libraries.splitlines()[1:]:
            dependency = line.strip().split(" (", 1)[0]
            if not dependency.startswith(("/usr/lib/", "/System/Library/")):
                raise RuntimeError(f"Unbundled macOS dependency: {dependency}")
        minimum = macos_minimum(run(macos_tool('otool'), '-l', str(binary)))
        supported = tuple(map(int, os.environ.get('MACOSX_DEPLOYMENT_TARGET', '11.0').split('.')))
        if (minimum + (0,) * 3)[:3] > (supported + (0,) * 3)[:3]:
            raise RuntimeError('Mach-O executable exceeds the supported macOS deployment target')
        if sys.platform != 'darwin':
            print('Darwin executable statically checked; runtime smoke test requires macOS')
            return
    version = run(str(binary), "--version")
    if not version.startswith(name + " ") or (expected_version is not None and version != f"{name} {expected_version}"):
        raise RuntimeError("Executable version smoke test failed")
    print(version)


def package_linux(binary, output, stage):
    shutil.copy2(binary, stage / "focus-editor")
    shutil.copy2(binary.with_name("focus-editor-server"), stage / "focus-editor-server")
    shutil.copy2("scripts/release/INSTALL-linux.txt", stage / "INSTALL.txt")
    shutil.copy2("LICENSE", stage / "LICENSE")
    shutil.copy2("THIRD_PARTY_NOTICES.txt", stage / "THIRD_PARTY_NOTICES.txt")
    assets = ("focus-editor", "focus-editor-server", "INSTALL.txt", "LICENSE", "THIRD_PARTY_NOTICES.txt")
    with tarfile.open(output, "w:gz") as archive:
        for name in assets:
            archive.add(stage / name, arcname=name)
    with tarfile.open(output) as archive:
        if set(archive.getnames()) != set(assets):
            raise RuntimeError("Unexpected Linux archive contents")
        for name in ("focus-editor", "focus-editor-server"):
            if not archive.getmember(name).mode & 0o111:
                raise RuntimeError("Packaged executable lost its execute permission")


def verify_macos_bundle(app, version, target):
    contents = app / 'Contents'
    with (contents / 'Info.plist').open('rb') as stream:
        info = plistlib.load(stream)
    if (info['CFBundleExecutable'] != 'focus-editor' or
            info['CFBundleShortVersionString'] != version.split('-', 1)[0].split('+', 1)[0] or
            info['LSMinimumSystemVersion'] != os.environ.get('MACOSX_DEPLOYMENT_TARGET', '11.0')):
        raise RuntimeError('Packaged macOS bundle metadata differs from the release')
    with (contents / '_CodeSignature/CodeResources').open('rb') as stream:
        seals = plistlib.load(stream)
    if not isinstance(seals.get('files2'), dict) or not seals['files2']:
        raise RuntimeError('Missing macOS resource seals')
    for relative, seal in seals['files2'].items():
        resource = contents / relative
        if not resource.resolve().is_relative_to(contents.resolve()) or resource.is_symlink():
            raise RuntimeError('Invalid macOS sealed resource path')
        if isinstance(seal, dict):
            for key, algorithm in (('hash', 'sha1'), ('hash2', 'sha256')):
                if key in seal and hashlib.new(algorithm, resource.read_bytes()).digest() != seal[key]:
                    raise RuntimeError('macOS resource seal mismatch')
    for name in ('focus-editor', 'focus-editor-server'):
        executable = contents / 'MacOS' / name
        if not executable.is_file() or executable.is_symlink() or not executable.stat().st_mode & 0o111:
            raise RuntimeError('Packaged macOS executable is missing or not executable')
        verify_binary(executable, target, name, version)
        # rcodesign verifies Mach-O code hashes on Linux, not Gatekeeper policy.
        verify_adhoc(executable)


def package_macos(binary, output, stage, target):
    metadata = json.loads(run("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"))
    version = next(p["version"] for p in metadata["packages"] if p["name"] == "focus-editor")
    app = stage / "Focus Editor.app"
    contents = app / "Contents"
    (contents / "MacOS").mkdir(parents=True)
    (contents / "Resources").mkdir()
    executable = contents / "MacOS/focus-editor"
    shutil.copy2(binary, executable)
    shutil.copy2(binary.with_name("focus-editor-server"), contents / "MacOS/focus-editor-server")
    shutil.copy2("LICENSE", contents / "Resources/LICENSE")
    shutil.copy2("THIRD_PARTY_NOTICES.txt", contents / "Resources/THIRD_PARTY_NOTICES.txt")
    # Keep the bundle's minimum OS aligned with the release build environment.
    with (contents / "Info.plist").open("wb") as stream:
        plistlib.dump({
            "CFBundleIdentifier": "io.github.nfranchet.focus-editor",
            "CFBundleName": "Focus Editor",
            "CFBundleDisplayName": "Focus Editor",
            "CFBundleExecutable": "focus-editor",
            "CFBundlePackageType": "APPL",
            "CFBundleInfoDictionaryVersion": "6.0",
            "CFBundleShortVersionString": version.split("-", 1)[0].split("+", 1)[0],
            "CFBundleVersion": version.split("-", 1)[0].split("+", 1)[0],
            "LSMinimumSystemVersion": os.environ.get("MACOSX_DEPLOYMENT_TARGET", "11.0"),
            "NSHighResolutionCapable": True,
        }, stream)
    # rcodesign recursively ad-hoc signs the app and both nested executables.
    run('rcodesign', 'sign', str(app))
    verify_macos_bundle(app, version, target)
    shutil.copy2(Path(__file__).with_name("INSTALL-macos.txt"), stage / "INSTALL.txt")
    shutil.copy2("LICENSE", stage / "LICENSE")
    shutil.copy2("THIRD_PARTY_NOTICES.txt", stage / "THIRD_PARTY_NOTICES.txt")
    assets = ("Focus Editor.app", "INSTALL.txt", "LICENSE", "THIRD_PARTY_NOTICES.txt")
    # Use plain tar headers so the updater can read entries without extensions.
    with tarfile.open(output, "w:gz", format=tarfile.USTAR_FORMAT) as archive:
        for name in assets:
            archive.add(stage / name, arcname=name)
    with tempfile.TemporaryDirectory(prefix="focus-release-smoke-") as extracted:
        with tarfile.open(output) as archive:
            extract(archive, extracted)
        app = Path(extracted) / "Focus Editor.app"
        verify_macos_bundle(app, version, target)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=RELEASE_TARGETS + MACOS_TARGETS)
    parser.add_argument("tag")
    args = parser.parse_args()
    binary = Path("target", args.target, "release/focus-editor").resolve(strict=True)
    version = validate_versions(args.tag)
    verify_binary(binary, args.target, expected_version=version)
    verify_binary(binary.with_name("focus-editor-server"), args.target, "focus-editor-server", version)
    destination = Path("dist").resolve()
    destination.mkdir(exist_ok=True)
    output = destination / asset_name(args.tag, args.target)
    with tempfile.TemporaryDirectory(prefix="focus-release-") as temporary:
        stage = Path(temporary) / "payload"
        stage.mkdir()
        if args.target.endswith("apple-darwin"):
            package_macos(binary, output, stage, args.target)
        else:
            package_linux(binary, output, stage)
    print(f"Verified release asset: {output.name}")


if __name__ == "__main__":
    main()
