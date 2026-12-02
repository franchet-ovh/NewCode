#!/usr/bin/env python3
"""Validate editor-only release assets and generate checksums."""
import argparse
from pathlib import Path
from package import MACOS_TARGETS, RELEASE_TARGETS, asset_name
from addon_release import digest


def generate(directory, tag, root=Path('.'), platform="linux"):
    groups = {
        "linux": (RELEASE_TARGETS, "SHA256SUMS"),
        "macos": (MACOS_TARGETS, "SHA256SUMS-macos"),
    }
    selected = list(groups.values()) if platform == "all" else [groups[platform]]
    expected = {asset_name(tag, target) for targets, _ in selected for target in targets}
    manifests = {manifest for _, manifest in selected}
    if {p.name for p in directory.iterdir()} - manifests != expected:
        raise RuntimeError('Unexpected or missing editor release assets')
    for name in expected:
        path = directory / name
        if not path.is_file() or path.is_symlink() or path.stat().st_size == 0:
            raise RuntimeError(f'Invalid release asset: {name}')
    for targets, manifest in selected:
        names = sorted(asset_name(tag, target) for target in targets)
        (directory / manifest).write_text(''.join(
            f'{digest(directory / name)}  {name}\n' for name in names))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("tag")
    parser.add_argument("--platform", choices=("linux", "macos", "all"), default="linux")
    args = parser.parse_args()
    generate(args.directory, args.tag, platform=args.platform)
