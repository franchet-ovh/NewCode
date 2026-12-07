#!/usr/bin/env python3
"""Prepare an editor version-bump PR, optionally including addon minor bumps."""
import argparse
import re
import shutil
import sys
import tomllib

from publish_addon import next_version, release_pages, stable
from github_api import api
from release_addon import DEFAULT_REPO, bump_version, gh, contents, create_pr, prepare_changes
from addon_index import remote
from prepare_version import editor_version_files

def validate_version(version):
    if not isinstance(version, str):
        raise ValueError('Editor releases require a stable x.y.z version')
    try:
        stable(version)
    except ValueError as error:
        raise ValueError(f'Editor releases require a stable x.y.z version: {version!r}') from error


def source_version(repo):
    sha = gh('api', f'repos/{repo}/commits/main', '--jq', '.sha')
    if not re.fullmatch(r'[0-9a-f]{40}', sha):
        raise ValueError('GitHub returned an invalid main commit SHA')
    manifest = tomllib.loads(gh('api', f'repos/{repo}/contents/Cargo.toml?ref={sha}',
                               '-H', 'Accept: application/vnd.github.raw+json'))
    if manifest['package']['name'] != 'focus-editor':
        raise ValueError('The main Cargo package must be focus-editor')
    version = manifest['package']['version']
    validate_version(version)
    return sha, version


def release_versions(repo):
    """Editor tags may have a v prefix; addon tags are a separate version stream."""
    versions = set()
    for page in release_pages(repo, query=gh):
        for release in page:
            version = release['tag_name'].removeprefix('v')
            try:
                stable(version)
            except ValueError:
                continue
            # Draft releases reserve their versions too.
            versions.add(version)
    return sorted(versions, key=stable)


def run(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    version = parser.add_mutually_exclusive_group()
    version.add_argument('--version', help='Explicit stable editor version; defaults to the next patch')
    for bump in ('major', 'minor', 'patch'):
        version.add_argument(f'--{bump}', action='store_const', dest='bump', const=bump,
                             help=f'Apply a SemVer {bump} bump using the highest source or released/reserved version')
    parser.add_argument('--with-addon', action='store_true',
                        help='Include independent minor addon bumps in the same version PR')
    parser.add_argument('--repo', default=DEFAULT_REPO, help=f'GitHub owner/repo (default: {DEFAULT_REPO})')
    args = parser.parse_args(argv)
    if not re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', args.repo):
        parser.error('--repo must be owner/repo')
    if args.version:
        validate_version(args.version)
    if not shutil.which('gh'):
        raise RuntimeError('GitHub CLI (gh) is required; install it and run gh auth login')
    gh('auth', 'status')
    sha, current = source_version(args.repo)
    versions = release_versions(args.repo)
    chosen = args.version or bump_version(current, versions, args.bump or 'patch')
    if stable(chosen) <= stable(current):
        raise ValueError('Select a newer version than the current main package')
    next_version(current, versions, chosen)
    changes = editor_version_files(contents(args.repo, sha, 'Cargo.toml'), contents(args.repo, sha, 'Cargo.lock'), chosen)
    releases = [('editor', chosen)]
    if args.with_addon:
        index, _ = remote(args.repo, sha)
        tree = api(args.repo, f'git/trees/{sha}?recursive=1')
        if tree.get('truncated'):
            raise ValueError('GitHub truncated the source tree')
        paths = {item['path'] for item in tree['tree'] if item['type'] == 'blob'}
        selected = sorted(a['id'] for a in index['addons'] if a['path'] + '/addon.toml' in paths)
        addon_changes, addon_releases = prepare_changes(args.repo, sha, index, selected, bump='minor')
        changes.update(addon_changes)
        releases.extend(addon_releases)
    create_pr(args.repo, sha, changes, releases, title=f'chore: release editor {chosen}')


def main(argv=None):
    try:
        run(argv)
    except KeyboardInterrupt:
        print('\nRelease cancelled.', file=sys.stderr)
        return 130
    except (RuntimeError, ValueError, KeyError, TypeError, OSError) as error:
        print(f'Error: {error}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
