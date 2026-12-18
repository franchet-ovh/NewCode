#!/usr/bin/env python3
"""Prepare an editor version-bump PR, optionally including addon minor bumps."""
import argparse
import base64
import re
import shutil
import sys
import tomllib
import uuid

from addon_release import bump_version, next_version, stable, version_files
from github_api import api, gh, release_pages
from release_addon import DEFAULT_REPO, contents
from addon_index import encode, ensure_plan, entry, remote
from prepare_version import editor_version_files


def create_pr(repo, sha, changes, releases, title):
    # A single tree/commit publishes the complete batch to the new branch.
    tree = []
    for path, content in sorted(changes.items()):
        blob = api(repo, 'git/blobs', {'content': base64.b64encode(content.encode()).decode(), 'encoding': 'base64'})
        tree.append({'path': path, 'mode': '100644', 'type': 'blob', 'sha': blob['sha']})
    base = api(repo, f'git/commits/{sha}')
    tree = api(repo, 'git/trees', {'base_tree': base['tree']['sha'], 'tree': tree})
    commit = api(repo, 'git/commits', {'message': title, 'tree': tree['sha'], 'parents': [sha]})
    branch = f'release/addons-{sha[:12]}-{uuid.uuid4().hex[:12]}'
    api(repo, 'git/refs', {'ref': f'refs/heads/{branch}', 'sha': commit['sha']})
    url = f'https://github.com/{repo}/tree/{branch}'
    body = ('Prepare independently versioned releases:\n\n' +
            '\n'.join(f'- `{addon}`: `{version}`' for addon, version in releases) +
            '\n\nAfter merging, main CI builds the committed versions. The addon index exposes downloads only after successful publication.')
    try:
        pull = api(repo, 'pulls', {'title': title, 'head': branch, 'base': 'main', 'body': body})
    except (RuntimeError, OSError) as error:
        raise RuntimeError(f'Branch created: {url}\nPR creation failed: {error}\n'
                           f'Create a PR from {branch} to main; do not rerun the helper for this release.') from error
    print(f"Release PR created: {pull['html_url']}\nMerge after review and CI to publish the addons.")


def prepare_addon_changes(repo, sha, index, selected):
    releases = []
    changes = {}
    for addon in selected:
        path = f'addons/{addon}'
        files = {name: contents(repo, sha, f'{path}/{name}')
                 for name in ('addon.toml', 'Cargo.toml', 'Cargo.lock')}
        manifest = tomllib.loads(files['addon.toml'])
        if manifest['id'] != addon:
            raise ValueError('Addon manifest ID does not match its directory')
        versions = [item['version'] for item in entry(index, addon)['versions']]
        version = bump_version(manifest['version'], versions, 'minor')
        prepared = version_files(files['addon.toml'], files['Cargo.toml'], files['Cargo.lock'], version)
        changes.update({f'{path}/{name}': text for name, text in prepared.items()})
        index = ensure_plan(index, tomllib.loads(prepared['addon.toml']))
        releases.append((addon, version))
    if releases:
        changes['addons.json'] = encode(index)
    return changes, releases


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
        addon_changes, addon_releases = prepare_addon_changes(args.repo, sha, index, selected)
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
