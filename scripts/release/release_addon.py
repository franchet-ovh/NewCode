#!/usr/bin/env python3
"""Dispatch the Release addon workflow for selected addons on main."""
import argparse
import os
import re
import shutil
import sys
import tomllib

from addon_index import entry, remote
from addon_release import bump_version, editor_compatibility, next_version, stable
from github_api import api, gh

DEFAULT_REPO = 'franchet-ovh/NewCode'
WORKFLOW = 'actions/workflows/release-addon.yml/dispatches'


class Cancelled(Exception):
    pass


def discover(repo):
    """Read the registry at a single immutable main revision."""
    sha = gh('api', f'repos/{repo}/commits/main', '--jq', '.sha')
    if not re.fullmatch(r'[0-9a-f]{40}', sha):
        raise ValueError('GitHub returned an invalid main commit SHA')
    index, _ = remote(repo, sha)
    return sha, index


def contents(repo, sha, path):
    return gh('api', f'repos/{repo}/contents/{path}?ref={sha}',
              '-H', 'Accept: application/vnd.github.raw+json')


def version_choices(current, versions):
    choices = []
    for bump, label in [
        ('patch', 'Patch — backward-compatible fixes'),
        ('minor', 'Minor — backward-compatible features'),
        ('major', 'Major — incompatible changes'),
    ]:
        try:
            version = bump_version(current, versions, bump)
        except ValueError:
            continue
        choices.append((bump, f'{version}  ({label})'))
    return choices


def choose(title, choices, default=None):
    print(f'\n{title}')
    for index, (_, label) in enumerate(choices, 1):
        suffix = ' [default]' if index == default else ''
        print(f'  {index}) {label}{suffix}')
    print('  0) Cancel')
    while True:
        answer = input('Choice: ').strip()
        if answer.lower() in ('0', 'q', 'quit', 'cancel'):
            raise Cancelled()
        if not answer and default is not None:
            return choices[default - 1][0]
        if answer.isascii() and answer.isdigit() and 1 <= int(answer) <= len(choices):
            return choices[int(answer) - 1][0]
        print(f'Enter a number from 1 to {len(choices)}, or 0 to cancel.')


def select_version(current, versions):
    print(f'\nSource version: {current}')
    print(f'Highest released/reserved version: {versions[-1] if versions else "none"}')
    choices = version_choices(current, versions)
    bump = choose('Select the next stable SemVer version:',
                     [*choices, (None, 'Custom stable version')], default=1)
    if bump is not None:
        return {'bump': bump}
    while True:
        version = input('Version (x.y.z; q to cancel): ').strip()
        if version.lower() in ('q', 'quit', 'cancel'):
            raise Cancelled()
        if not version:
            print('Enter a stable x.y.z version')
            continue
        try:
            return {'version': next_version(current, versions, version)}
        except ValueError as error:
            print(error)


def run(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument('--addon', action='append', help='Addon ID; repeat to select several; prompt if omitted')
    selection.add_argument('--all', action='store_true', help='Select all addons discovered on main')
    version = parser.add_mutually_exclusive_group()
    version.add_argument('--version', help='Explicit stable x.y.z version for every selected addon')
    for bump in ('major', 'minor', 'patch'):
        version.add_argument(f'--{bump}', action='store_const', dest='bump', const=bump,
                             help=f'Automatically apply a SemVer {bump} bump to each selected addon')
    parser.add_argument('--repo', default=DEFAULT_REPO, help=f'GitHub owner/repo (default: {DEFAULT_REPO})')
    parser.add_argument('--from', dest='editor_from', default='', help='Set inclusive minimum supported editor version (x.y.z)')
    parser.add_argument('--to', dest='editor_to', default='', help='Set exclusive maximum supported editor version (x.y.z)')
    args = parser.parse_args(argv)
    if not re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', args.repo):
        parser.error('--repo must be owner/repo')
    if not sys.stdin.isatty() and (not (args.addon or args.all) or not (args.version or args.bump)):
        parser.error('Noninteractive use requires --addon or --all, and --version, --major, --minor, or --patch')
    if args.version:
        stable(args.version)
    for bound in (args.editor_from, args.editor_to):
        if bound:
            stable(bound)
    if not shutil.which('gh'):
        raise RuntimeError('GitHub CLI (gh) is required; install it and run gh auth login')
    # Installation tokens authenticate repository endpoints but cannot query the current user.
    if not os.environ.get('GH_TOKEN'):
        gh('auth', 'status')
    sha, index = discover(args.repo)
    # Historical addons can remain in the index after their source is removed.
    tree = api(args.repo, f'git/trees/{sha}?recursive=1')
    if tree.get('truncated'):
        raise ValueError('GitHub truncated the source tree')
    paths = {item['path'] for item in tree['tree'] if item['type'] == 'blob'}
    addons = {a['id']: a['path'] for a in index['addons'] if a['path'] + '/addon.toml' in paths}
    if not addons:
        raise ValueError('No indexed source addons found on main')
    if args.all:
        selected = sorted(addons)
    elif args.addon:
        selected = list(dict.fromkeys(args.addon))
    else:
        selected = [choose('Select an addon:', [(a, a) for a in sorted(addons)])]
    for addon in selected:
        if addon not in addons:
            raise ValueError(f'Unknown addon: {addon}. Available: {", ".join(sorted(addons))}')
    requests = []
    for addon in selected:
        inputs = {'addon': addon}
        if not args.bump or args.editor_from or args.editor_to:
            manifest = tomllib.loads(contents(args.repo, sha, f'{addons[addon]}/addon.toml'))
            if manifest['id'] != addon:
                raise ValueError(f'Addon manifest ID does not match {addon}')
        if args.bump:
            inputs['bump'] = args.bump
        else:
            item = entry(index, addon)
            versions = sorted([manifest['version'], *(v['version'] for v in item['versions'])], key=stable)
            if args.version:
                inputs['version'] = next_version(manifest['version'], versions, args.version)
            else:
                print(f'\nAddon: {addon}')
                inputs.update(select_version(manifest['version'], versions))
        if args.editor_from or args.editor_to:
            editor_compatibility(manifest, args.editor_from, args.editor_to)
        if args.editor_from:
            inputs['editor_from'] = args.editor_from
        if args.editor_to:
            inputs['editor_to'] = args.editor_to
        requests.append(inputs)

    for position, inputs in enumerate(requests):
        try:
            run = api(args.repo, WORKFLOW,
                      {'ref': 'main', 'inputs': inputs, 'return_run_details': True})
            print(f"{inputs['addon']}: {run['html_url']}", flush=True)
        except (RuntimeError, ValueError, KeyError, TypeError, OSError) as error:
            remaining = ', '.join(item['addon'] for item in requests[position + 1:]) or 'none'
            raise RuntimeError(f"Could not confirm dispatch for {inputs['addon']}: {error}\n"
                               f"Addons still awaiting dispatch: {remaining}") from error


def main(argv=None):
    try:
        run(argv)
    except (Cancelled, EOFError, KeyboardInterrupt):
        print('\nRelease cancelled.', file=sys.stderr)
        return 130
    except (RuntimeError, ValueError, KeyError, TypeError, OSError) as error:
        print(f'Error: {error}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
