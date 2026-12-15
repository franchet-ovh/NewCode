#!/usr/bin/env python3
"""Build addons independently, stage release assets, and optionally install them."""
import argparse
from contextlib import nullcontext
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import json
import tomllib

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts/release"))
from addon_release import CONTAINER_TARGETS, manifests, assets
sys.path.insert(0, str(ROOT / "scripts/ci"))
from changes import local_dependencies


def stage_addon(path, manifest, output, staging, target, local_build):
    if tomllib.loads((path.parent / "Cargo.toml").read_text())["package"]["version"] != manifest["version"]:
        raise ValueError("Addon manifest and Cargo versions differ")
    stage = staging / manifest["id"]
    stage.mkdir(parents=True, exist_ok=True)
    text = path.read_text()
    if "target" not in manifest:
        text = f"target = {json.dumps(target)}\n" + text
    if local_build:
        text = f"local_build = {json.dumps(local_build)}\n" + text
    (stage / "addon.toml").write_text(text)
    sources = {manifest["executable"]: output / Path(manifest["executable"]).name,
               manifest["icon"]: path.parent / manifest["icon"],
               "LICENSE": path.parent / "LICENSE" if (path.parent / "LICENSE").is_file() else ROOT / "LICENSE",
               "THIRD_PARTY_NOTICES.txt": path.parent / "THIRD_PARTY_NOTICES.txt" if (path.parent / "THIRD_PARTY_NOTICES.txt").is_file() else ROOT / "THIRD_PARTY_NOTICES.txt"}
    for relative in assets(manifest):
        if relative == "addon.toml":
            continue
        destination = stage / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(sources[relative], destination)
    print(f"Staged {stage}", flush=True)
    return stage


def install_container_addons(targets, data_root, selected, local_build):
    output = ROOT / "target"
    editor = output / "release" / "focus-editor"
    workspace_addons = [(path, manifest) for path, manifest in selected
                        if manifest.get("execution") == "workspace"]
    with tempfile.TemporaryDirectory(prefix="focus-container-addons-") as directory:
        staging = Path(directory)
        archives = []
        for target in dict.fromkeys(targets):
            for path, manifest in workspace_addons:
                addon = manifest["id"]
                archive_path = staging / f"{addon}-{target}.tar.gz"
                try:
                    subprocess.run(
                        ["cargo", "zigbuild", "--locked", "--release", "--target", target,
                         "--manifest-path", str(path.parent / "Cargo.toml"), "--target-dir", str(output)],
                        cwd=ROOT, check=True,
                    )
                    stage = stage_addon(path, manifest, output / target / "release",
                                        staging / target, target, local_build)
                    # The manifest lets the importer validate the archive without running the foreign binary.
                    with tarfile.open(archive_path, "w:gz") as archive:
                        for name in assets(manifest):
                            archive.add(stage / name, arcname=name, recursive=False)
                except (OSError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
                    raise SystemExit(f"Cannot build or package container addon {addon} for {target}: {error}")
                archives.append((addon, target, archive_path))
        for addon, target, archive_path in archives:
            try:
                subprocess.run([str(editor), "--import-container-addon", str(archive_path), str(data_root)],
                               check=True)
            except (OSError, subprocess.CalledProcessError) as error:
                raise SystemExit(f"Cannot import container addon {addon} for {target}: {error}")


def main():
    definitions = manifests(ROOT)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--target")
    parser.add_argument("--install", action="store_true")
    parser.add_argument("--data-root", type=Path, help="Application data root for installed addons and container packages")
    parser.add_argument("--test", action="store_true")
    parser.add_argument("--addon", action="append", choices=[m["id"] for _, m in definitions])
    parser.add_argument("--container-target", action="append", choices=CONTAINER_TARGETS)
    args = parser.parse_args()
    if args.container_target:
        if args.target or args.release or args.install or args.test or args.addon or not args.data_root:
            parser.error("--container-target requires --data-root and cannot be combined with other build options")
        local_build = os.environ.get("FOCUS_LOCAL_BUILD_TIMESTAMP")
        if not local_build:
            parser.error("--container-target requires the source install's FOCUS_LOCAL_BUILD_TIMESTAMP")
        install_container_addons(args.container_target, args.data_root, definitions, local_build)
        return
    if args.test and args.install:
        parser.error("--test and --install cannot be combined")
    selected = [(p, m) for p, m in definitions if not args.addon or m["id"] in args.addon]
    projects = [p.parent / "Cargo.toml" for p, _ in selected]
    if args.test:
        ordered, seen = [], set()
        def visit(project):
            project = project.resolve()
            if project in seen:
                return
            seen.add(project)
            for dependency in sorted(local_dependencies(project)):
                visit(dependency)
            ordered.append(project)
        for project in projects:
            visit(project)
        projects = ordered
    for project in projects:
        if args.test:
            subprocess.run(["cargo", "fmt", "--check", "--manifest-path", str(project)], cwd=ROOT, check=True)
        command = ["cargo", "test" if args.test else "build", "--locked", "--manifest-path", str(project), "--target-dir", str(ROOT / "target")]
        if args.release:
            command.append("--release")
        if args.target:
            command += ["--target", args.target]
        subprocess.run(command, cwd=ROOT, check=True)
    if args.test:
        return
    target = args.target or next(line.split(": ", 1)[1] for line in subprocess.check_output(["rustc", "-vV"], text=True).splitlines() if line.startswith("host: "))
    output = ROOT / "target"
    if args.target:
        output /= args.target
    output /= "release" if args.release else "debug"
    local_build = os.environ.get("FOCUS_LOCAL_BUILD_TIMESTAMP")
    # Keep timestamped payloads out of the release packager's staging directory.
    stage_context = (tempfile.TemporaryDirectory(prefix="focus-local-addons-") if local_build
                     else nullcontext(output / "addons"))
    with stage_context as stage_path:
        staging = Path(stage_path)
        for path, manifest in selected:
            stage_addon(path, manifest, output, staging, target, local_build)
        if args.install:
            script = ROOT / "scripts/release/install-addons.py"
            command = [sys.executable, str(script), "--source", str(staging)]
            for _, manifest in selected:
                command += ["--addon", manifest["id"]]
            editor = output / "focus-editor"
            if editor.is_file():
                command += ["--editor", str(editor)]
            if args.data_root:
                command += ["--data-root", str(args.data_root)]
            subprocess.run(command, check=True)


if __name__ == "__main__":
    main()
