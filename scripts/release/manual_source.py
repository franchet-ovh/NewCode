"""Preserve and verify a detached release commit across workflow jobs."""
import argparse
import os
from pathlib import Path
import subprocess

from github_api import api


def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()


def find_bundle(repo, run_id, artifact):
    artifacts = api(repo, f'actions/runs/{run_id}/artifacts?name={artifact}')['artifacts']
    if not artifacts:
        return ''
    if len(artifacts) != 1 or artifacts[0]['expired']:
        raise ValueError('Expected a single, unexpired source bundle for this run')
    return str(artifacts[0]['id'])


def create_bundle(base, bundle, changes, message):
    if git('rev-parse', 'HEAD') != base:
        raise ValueError('Expected the pinned dispatch checkout')
    git('switch', '--detach', base)
    for name, contents in changes.items():
        Path(name).write_text(contents)
    git('add', '--', *changes)
    git('-c', 'user.name=github-actions[bot]', '-c',
        'user.email=41898282+github-actions[bot]@users.noreply.github.com', 'commit', '-m', message)
    bundle.parent.mkdir(exist_ok=True)
    git('bundle', 'create', str(bundle), 'HEAD', f'^{base}')
    git('-c', 'advice.detachedHead=false', 'checkout', '--detach', base)


def restore(base, bundle, expected=None):
    if git('rev-parse', 'HEAD') != base:
        raise ValueError('Expected the pinned dispatch checkout')
    git('fetch', '--no-tags', str(bundle), 'HEAD')
    sha, *parents = git('rev-list', '--parents', '-1', 'FETCH_HEAD').split()
    if parents != [base] or (expected is not None and sha != expected):
        raise ValueError('Release bundle differs from the prepared source')
    git('checkout', '--detach', sha)
    if git('rev-parse', 'HEAD') != sha:
        raise ValueError('Release checkout differs from the prepared source')
    return sha


def push_tag(sha, tag):
    # The detached commit is not available to the REST refs API until pushed.
    git('-c', 'credential.helper=', '-c', 'credential.helper=!gh auth git-credential',
        'push', 'origin', f'{sha}:refs/tags/{tag}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('bundle', type=Path)
    args = parser.parse_args()
    restore(os.environ['BASE_SHA'], args.bundle, os.environ['RELEASE_SHA'])
