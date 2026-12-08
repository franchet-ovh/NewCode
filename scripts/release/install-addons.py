#!/usr/bin/env python3
"""Install release addon assets beside Focus Editor's logs; preserve addon state."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib


def data_root():
    if sys.platform == "darwin":
        return Path.home() / "Library/Application Support/focus-editor"
    value = os.environ.get("XDG_DATA_HOME", "")
    base = Path(value) if value and Path(value).is_absolute() else Path.home() / ".local/share"
    return base / "focus-editor"


def has_native_executable(directory):
    for item in directory.iterdir():
        if item.is_symlink() or not item.is_file() or not item.stat().st_mode & 0o111:
            continue
        with item.open("rb") as binary:
            if binary.read(4) in (b"\x7fELF", b"\xcf\xfa\xed\xfe"):
                return True
    return False


def install(source, destination, ids=None, editor="focus-editor"):
    source = Path(source).resolve(strict=True)
    installed = []
    # A standalone embedded package has its executable at the package root.
    single = ((source / "addon.toml").is_file() or (source / ".current").is_symlink()
              or has_native_executable(source))
    directories = [source] if single else sorted(source.iterdir())
    for directory in directories:
        if not directory.is_dir() or (not single and ids and directory.name not in ids):
            continue
        definition = directory / "addon.toml"
        legacy = definition.is_file()
        if legacy:
            manifest = tomllib.loads(definition.read_text())
        else:
            manifest = json.loads(subprocess.check_output(
                [str(editor), "--addon-info", str(directory)], text=True
            ))
        addon_id = manifest["id"]
        if not re.fullmatch(r"[A-Za-z0-9_-]+", addon_id) or (not single and directory.name != addon_id):
            raise ValueError("Invalid addon ID/directory")
        if ids and addon_id not in ids:
            continue
        subprocess.run(
            [str(editor), "--install-addon-directory", str(directory), str(destination)],
            check=True,
        )
        installed.append(Path(destination) / "addons" / addon_id)
    return installed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    here = Path(__file__).resolve().parent
    source = here / "addons"
    if not source.exists():
        source = here / "Focus Editor.app/Contents/Resources/addons"
    parser.add_argument("--addon", action="append", help="Install only this addon ID; repeat for several")
    parser.add_argument("--source", type=Path, default=source,
                        help="Addon collection or extracted addon release directory")
    parser.add_argument("--data-root", type=Path, default=data_root())
    parser.add_argument("--editor", default="focus-editor", help="Editor executable used to install the addon")
    args = parser.parse_args()
    for path in install(args.source, args.data_root, args.addon, args.editor):
        print(f"Installed {path}")


if __name__ == "__main__":
    main()
