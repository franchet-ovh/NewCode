"""Prepare, restore, and publish an immutable manual editor release."""
import argparse
import json
import os
from pathlib import Path
import subprocess

from addon_release import build_matrix, stable
from github_api import api, gh, release_pages
import platform_release as platform
from prepare_version import editor_version_files
from publish_addon import tag_sha
from publish_release import definition, repair_latest
from release_addon import bump_version

BUNDLE = Path('release-source/editor.bundle')
ARTIFACT = 'editor-release-source'


def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()


def versions(repo):
    names = [item['tag_name'] for page in release_pages(repo) for item in page]
    names.extend(ref.removeprefix('refs/tags/') for ref in git(
        'for-each-ref', '--format=%(refname)', 'refs/tags').splitlines())
    result = set()
    for name in names:
        version = name.removeprefix('v')
        try:
            stable(version)
        except ValueError:
            continue
        result.add(version)
    return result


def find_bundle(repo, run_id):
    artifacts = api(repo, f'actions/runs/{run_id}/artifacts?name={ARTIFACT}')['artifacts']
    if not artifacts:
        return ''
    if len(artifacts) != 1 or artifacts[0]['expired']:
        raise ValueError('Expected a single, unexpired source bundle for this run')
    return str(artifacts[0]['id'])


def prepare(repo, base, bump):
    if git('rev-parse', 'HEAD') != base:
        raise ValueError('Expected the pinned dispatch checkout')
    git('switch', '--detach', base)
    manifest, _ = definition('editor')
    version = bump_version(manifest['version'], versions(repo), bump)
    changes = editor_version_files(Path('Cargo.toml').read_text(), Path('Cargo.lock').read_text(), version)
    for name, contents in changes.items():
        Path(name).write_text(contents)
    git('add', '--', *changes)
    git('-c', 'user.name=github-actions[bot]', '-c',
        'user.email=41898282+github-actions[bot]@users.noreply.github.com',
        'commit', '-m', f'Release editor v{version}')
    BUNDLE.parent.mkdir(exist_ok=True)
    git('bundle', 'create', str(BUNDLE), 'HEAD', f'^{base}')
    git('-c', 'advice.detachedHead=false', 'checkout', '--detach', base)


def restore(base, expected=None):
    if git('rev-parse', 'HEAD') != base:
        raise ValueError('Expected the pinned dispatch checkout')
    git('fetch', '--no-tags', str(BUNDLE), 'HEAD')
    sha, *parents = git('rev-list', '--parents', '-1', 'FETCH_HEAD').split()
    if parents != [base] or (expected is not None and sha != expected):
        raise ValueError('Release bundle differs from the prepared source')
    git('checkout', '--detach', sha)
    if git('rev-parse', 'HEAD') != sha:
        raise ValueError('Release checkout differs from the prepared source')
    return sha


def packages(tag, manifest, directory):
    groups = {name: directory / f'release-editor-{platform.targets("editor", manifest, name)[0]}'
              for name in platform.PLATFORMS}
    combined = {'linux': directory / 'SHA256SUMS', 'macos': directory / 'SHA256SUMS-macos'}
    if set(directory.iterdir()) - set(combined.values()) != set(groups.values()):
        raise ValueError('Expected packages from all four editor targets')
    files = []
    for name, folder in groups.items():
        if not folder.is_dir() or folder.is_symlink():
            raise ValueError(f'Invalid artifact directory: {folder}')
        files.extend(platform.prepare('editor', manifest, tag, folder, name))
    for os_name, file in combined.items():
        lines = [(folder / f'SHA256SUMS-{name}').read_text()
                 for name, folder in groups.items() if name.startswith(os_name)]
        if file.is_symlink():
            raise ValueError(f'Invalid checksum path: {file}')
        file.write_text(''.join(sorted(lines, key=lambda line: line.split('  ', 1)[1])))
        files.append(file)
    return files


def release_record(repo, tag, marker):
    matches = [release for page in release_pages(repo) for release in page
               if release['tag_name'].removeprefix('v') == tag[1:]]
    if matches:
        if (len(matches) != 1 or matches[0]['tag_name'] != tag or
                matches[0]['body'] != marker or matches[0]['prerelease']):
            raise ValueError('Editor release already reserved for other inputs')
        return matches[0]
    return None


def publish(repo, sha, run_id, directory):
    if git('rev-parse', 'HEAD') != sha:
        raise ValueError('Release checkout differs from the tested SHA')
    manifest, tag = definition('editor')
    files = packages(tag, manifest, directory)
    existing = tag_sha(repo, tag)
    if existing not in (None, sha) or tag_sha(repo, tag[1:]) is not None:
        raise ValueError('Editor version is already tagged for other inputs')

    marker = f'Editor source: {sha}\nManual release run: {run_id}'
    release = release_record(repo, tag, marker)
    if release is not None and existing != sha:
        raise ValueError('Existing release tag differs from the tested SHA')
    if existing is None:
        # A detached commit is not available to the REST refs API until pushed.
        # A normal tag push fails if another writer has reserved a different SHA.
        git('-c', 'credential.helper=', '-c', 'credential.helper=!gh auth git-credential',
            'push', 'origin', f'{sha}:refs/tags/{tag}')
    if tag_sha(repo, tag) != sha:
        raise ValueError('Editor tag differs from the tested SHA')
    if release is None:
        release = api(repo, 'releases', {'tag_name': tag, 'name': tag, 'target_commitish': sha,
                                         'body': marker, 'draft': True, 'make_latest': 'false'})

    expected = {file.name for file in files}
    release_id = release['id']
    known = set(platform.assets(repo, tag, release_id=release_id))
    if known - expected or (not release['draft'] and known != expected):
        raise ValueError('Existing release has an unexpected asset set')
    # Verify existing files first, so a conflict leaves the draft untouched.
    for file in sorted(files, key=lambda file: file.name not in known):
        platform.upload(repo, tag, file, release_id=release_id)
    if set(platform.assets(repo, tag, release_id=release_id)) != expected or tag_sha(repo, tag) != sha:
        raise ValueError('Release assets or tag changed before publication')
    if release['draft']:
        gh('release', 'edit', tag, '--repo', repo, '--draft=false', '--latest=false')
    repair_latest(repo)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=('find-bundle', 'prepare', 'restore', 'publish'))
    args = parser.parse_args()
    if args.command == 'restore':
        sha = restore(os.environ['BASE_SHA'], os.environ.get('RELEASE_SHA'))
        matrix = {'include': [dict(row, component='editor', release=True)
                              for row in build_matrix({})['include']]}
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            print(f'sha={sha}', f'matrix={json.dumps(matrix)}', sep='\n', file=output)
    elif args.command == 'find-bundle':
        artifact_id = find_bundle(os.environ['GH_REPO'], os.environ['GITHUB_RUN_ID'])
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            print(f'artifact-id={artifact_id}', file=output)
    elif args.command == 'prepare':
        prepare(os.environ['GH_REPO'], os.environ['BASE_SHA'], os.environ['BUMP'])
    else:
        publish(os.environ['GH_REPO'], os.environ['RELEASE_SHA'], os.environ['GITHUB_RUN_ID'], Path('dist'))


if __name__ == '__main__':
    main()
