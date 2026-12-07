#!/usr/bin/env python3
"""Package and publish the exact editor/addon revision selected by main CI."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

import addon_index
import publish_addon
from addon_release import stable
from checksums import generate
from github_api import api, gh
from prepare_version import validate_versions

ROOT = Path(__file__).resolve().parents[2]


def definition(component):
    if component == 'editor':
        manifest = tomllib.loads((ROOT / 'Cargo.toml').read_text())['package']
        if manifest['name'] != 'focus-editor':
            raise ValueError('Expected the editor Cargo package')
        stable(manifest['version'])
        return manifest, f"v{manifest['version']}"
    if not re.fullmatch(r'[A-Za-z0-9_-]+', component):
        raise ValueError('Invalid addon ID')
    manifest, item = publish_addon.check(component)
    return manifest, item['release']


def source(sha):
    if not re.fullmatch(r'[0-9a-f]{40}', sha or ''):
        raise ValueError('Expected a full immutable source SHA')
    if subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip() != sha:
        raise ValueError('Checked-out source differs from the tested SHA')
    subprocess.run(['git', 'merge-base', '--is-ancestor', sha, 'origin/main'], cwd=ROOT, check=True)


def reserve_editor(repo, tag, sha):
    release = api(repo, f'releases/tags/{tag}', missing=True)
    existing = publish_addon.tag_sha(repo, tag)
    marker = f'Editor source: {sha}'
    if release is not None:
        if existing != sha or marker not in (release.get('body') or '').splitlines():
            raise ValueError('Editor version already reserved for other inputs; bump the version')
        return not release['draft']
    if existing is not None and existing != sha:
        raise ValueError('Editor tag points to another commit; tags are never moved')
    gh('release', 'create', tag, '--repo', repo, '--target', sha, '--title', tag,
       '--draft', '--notes', marker, '--latest=false')
    return False


def publish(component, sha, directory):
    source(sha)
    manifest, tag = definition(component)
    repo = os.environ['GH_REPO']
    if component == 'editor':
        validate_versions(tag, ROOT)
        generate(directory, tag, ROOT, platform='all')
        done = reserve_editor(repo, tag, sha)
    else:
        publish_addon.finalize(component, tag, directory)
        _, done, reserved = publish_addon.reserve(component, sha)
        if reserved != sha:
            raise ValueError('Rerun the original release source; the tested SHA must match its tag')
    if done:
        print(f'{tag} is already published; repairing registration/latest only')
    else:
        gh('release', 'upload', tag, '--repo', repo,
           *(str(p) for p in sorted(directory.iterdir())), '--clobber')
        gh('release', 'edit', tag, '--repo', repo, '--draft=false', '--latest=false')
    if component == 'editor':
        # Repair latest even when an older release finishes after a newer one.
        releases = [r for page in publish_addon.release_pages(repo) for r in page
                    if not r['draft'] and not r['prerelease']]
        versions = []
        for release in releases:
            try:
                versions.append((stable(release['tag_name'].removeprefix('v')), release['tag_name']))
            except ValueError:
                continue
        if versions:
            gh('release', 'edit', max(versions)[1], '--repo', repo, '--latest=true')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=['package', 'plan', 'publish', 'index'])
    parser.add_argument('--component', required=True)
    parser.add_argument('--source-sha')
    parser.add_argument('--target')
    args = parser.parse_args()
    manifest, tag = definition(args.component)
    if args.command == 'package':
        if args.component == 'editor':
            subprocess.run([sys.executable, str(ROOT / 'scripts/release/package.py'), args.target, tag], check=True, cwd=ROOT)
        else:
            subprocess.run([sys.executable, str(ROOT / 'scripts/release/publish_addon.py'), 'package', '--addon', args.component, '--tag', tag, '--target', args.target], check=True, cwd=ROOT)
        return
    source(args.source_sha)
    if args.command == 'plan':
        if args.component != 'editor':
            addon_index.ensure_remote_plan(os.environ['GH_REPO'], manifest)
    elif args.command == 'publish':
        publish(args.component, args.source_sha, ROOT / 'dist')
    elif args.component != 'editor':
        addon_index.update_remote(os.environ['GH_REPO'], args.component, tag)


if __name__ == '__main__':
    main()
