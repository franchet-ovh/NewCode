#!/usr/bin/env python3
"""Dispatch the Release editor workflow on main."""
import argparse
import re
import shutil
import sys

from addon_release import stable
from github_api import api
import release_addon

WORKFLOW = 'actions/workflows/release-editor.yml/dispatches'


def run(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    version = parser.add_mutually_exclusive_group()
    version.add_argument('--version', help='Explicit stable editor version')
    for bump in ('major', 'minor', 'patch'):
        version.add_argument(f'--{bump}', action='store_const', dest='bump', const=bump,
                             help=f'Apply a SemVer {bump} bump' + (' (default)' if bump == 'patch' else ''))
    parser.add_argument('--with-addon', action='store_true',
                        help='Also dispatch a minor release for each indexed source addon')
    parser.add_argument('--repo', default=release_addon.DEFAULT_REPO,
                        help=f'GitHub owner/repo (default: {release_addon.DEFAULT_REPO})')
    args = parser.parse_args(argv)
    if not re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', args.repo):
        parser.error('--repo must be owner/repo')
    if args.version is not None:
        stable(args.version)
        inputs = {'version': args.version}
    else:
        inputs = {'bump': args.bump or 'patch'}
    if not shutil.which('gh'):
        raise RuntimeError('GitHub CLI (gh) is required; install it and run gh auth login')
    workflow_run = api(args.repo, WORKFLOW, {'ref': 'main', 'inputs': inputs, 'return_run_details': True})
    print(f"editor: {workflow_run['html_url']}", flush=True)
    if args.with_addon:
        release_addon.run(['--repo', args.repo, '--all', '--minor'])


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
