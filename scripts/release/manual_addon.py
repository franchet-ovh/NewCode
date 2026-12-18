"""Prepare and publish a tested addon release from a detached commit."""
import argparse
import json
import os
from pathlib import Path
from shutil import copyfile
from tempfile import TemporaryDirectory

import addon_index
from addon_release import (archive_name, build_matrix, bump_version, digest, index_name, next_version,
                           release_targets, stable, version_files)
from github_api import api, gh, release_pages
import manual_source
import platform_release as platform
import publish_addon

BUNDLE = Path('release-source/addon.bundle')
ARTIFACT = 'addon-release-source'


def version_history(repo, addon):
    index, _ = addon_index.remote(repo)
    versions = {item['version'] for item in addon_index.entry(index, addon)['versions']}
    prefix = f'addon_{addon}_'
    tags = manual_source.git('for-each-ref', '--format=%(refname:strip=2)', f'refs/tags/{prefix}*').splitlines()
    tags.extend(item['tag_name'] for page in release_pages(repo) for item in page)
    for tag in tags:
        if tag.startswith(prefix):
            version = tag.removeprefix(prefix)
            try:
                stable(version)
            except ValueError:
                continue
            versions.add(version)
    return versions


def prepare(repo, base, addon, bump, explicit, lower, upper):
    path, manifest = publish_addon.definition(addon)
    current = manifest['version']
    versions = version_history(repo, addon)
    if explicit:
        version = next_version(current, [current, *versions], explicit)
    else:
        version = bump_version(current, versions, bump)
    changes = version_files(path.read_text(), path.with_name('Cargo.toml').read_text(),
                            path.with_name('Cargo.lock').read_text(), version, lower, upper)
    manual_source.create_bundle(base, BUNDLE, {str(path.with_name(name)): data for name, data in changes.items()},
                                f'Release addon {addon} {version}')


def prepare_assets(addon, tag, manifest, directory, stage):
    groups = {f'release-{addon}-{target}' for target in release_targets(manifest)}
    if {path.name for path in directory.iterdir()} != groups:
        raise ValueError('Expected packages from all configured addon targets')
    for group in sorted(groups):
        folder = directory / group
        if not folder.is_dir() or folder.is_symlink() or len(list(folder.iterdir())) != 2:
            raise ValueError(f'Invalid addon artifact directory: {group}')
        target = group.removeprefix(f'release-{addon}-')
        expected = {index_name(target), archive_name(tag, target, addon)}
        if {file.name for file in folder.iterdir()} != expected:
            raise ValueError(f'Unexpected files in addon artifact: {group}')
        for file in folder.iterdir():
            if not file.is_file() or file.is_symlink():
                raise ValueError(f'Invalid addon artifact: {file.name}')
            copyfile(file, stage / file.name)
    publish_addon.finalize(addon, tag, stage)
    catalog = json.loads((stage / 'addons.json').read_text())
    addon_index.validate_packages(addon, dict(manifest, release=tag, packages=catalog['packages']))
    for name in platform.PLATFORMS:
        targets = platform.targets(addon, manifest, name)
        files = sorted(filename for target in targets
                       for filename in (index_name(target), archive_name(tag, target, addon)))
        if files:
            (stage / f'SHA256SUMS-{name}').write_text(
                ''.join(f'{digest(stage / file)}  {file}\n' for file in files))
    return sorted(stage.iterdir())


def marker(sha, run_id):
    return f'Addon source: {sha}\nManual release run: {run_id}'


def publish_assets(repo, tag, sha, run_id, files):
    existing = publish_addon.tag_sha(repo, tag)
    if existing not in (None, sha):
        raise ValueError(f'{tag} is already tagged for other inputs')
    notes = marker(sha, run_id)
    matches = [item for page in release_pages(repo) for item in page if item['tag_name'] == tag]
    if matches:
        release, = matches
        if existing != sha or release['body'] != notes or release['prerelease']:
            raise ValueError(f'{tag} is already reserved for other inputs')
    else:
        if existing is None:
            manual_source.push_tag(sha, tag)
        if publish_addon.tag_sha(repo, tag) != sha:
            raise ValueError('Addon tag differs from the tested SHA')
        release = api(repo, 'releases', {'tag_name': tag, 'name': tag, 'target_commitish': sha,
                                         'body': notes, 'draft': True, 'make_latest': 'false'})
    release_id = release['id']
    expected = {file.name for file in files}
    known = set(platform.assets(repo, tag, release_id=release_id))
    if known - expected or (not release['draft'] and known != expected):
        raise ValueError('Existing release has an unexpected asset set')
    for file in sorted(files, key=lambda file: file.name not in known):
        platform.upload(repo, tag, file, release_id=release_id)
    if set(platform.assets(repo, tag, release_id=release_id)) != expected or publish_addon.tag_sha(repo, tag) != sha:
        raise ValueError('Release assets or tag changed before publication')
    if release['draft']:
        gh('release', 'edit', tag, '--repo', repo, '--draft=false', '--latest=false')


def publish(repo, addon, sha, run_id, directory):
    if manual_source.git('rev-parse', 'HEAD') != sha:
        raise ValueError('Release checkout differs from the tested SHA')
    manifest, item = publish_addon.check(addon)
    tag = item['release']
    with TemporaryDirectory() as temporary:
        files = prepare_assets(addon, tag, manifest, directory, Path(temporary))
        publish_assets(repo, tag, sha, run_id, files)


def index_release(repo, addon, sha, run_id):
    if manual_source.git('rev-parse', 'HEAD') != sha:
        raise ValueError('Release checkout differs from the tested SHA')
    manifest, item = publish_addon.check(addon)
    tag = item['release']
    release = api(repo, f'releases/tags/{tag}')
    if (release['draft'] or release['prerelease'] or release['body'] != marker(sha, run_id)
            or publish_addon.tag_sha(repo, tag) != sha):
        raise ValueError('Expected the published release from this tested commit and run')
    addon_index.ensure_remote_plan(repo, manifest, incremental=True, detached_source=sha)
    addon_index.update_remote(repo, addon, tag)
    print(f"Published and indexed {tag}: {release['html_url']}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=('find-bundle', 'prepare', 'restore', 'publish', 'index'))
    args = parser.parse_args()
    repo = os.environ['GH_REPO']
    run_id = os.environ['GITHUB_RUN_ID']
    if args.command == 'find-bundle':
        artifact_id = manual_source.find_bundle(repo, run_id, ARTIFACT)
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            print(f'artifact-id={artifact_id}', file=output)
    elif args.command == 'prepare':
        prepare(repo, os.environ['BASE_SHA'], os.environ['ADDON'], os.environ['BUMP'],
                os.environ['ADDON_VERSION'], os.environ['EDITOR_FROM'], os.environ['EDITOR_TO'])
    elif args.command == 'restore':
        sha = manual_source.restore(os.environ['BASE_SHA'], BUNDLE)
        addon = os.environ['ADDON']
        manifest, _ = publish_addon.check(addon)
        matrix = {'include': [dict(row, component=addon, release=True)
                              for row in build_matrix(manifest)['include']]}
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            print(f'sha={sha}', f'matrix={json.dumps(matrix)}', sep='\n', file=output)
    elif args.command == 'publish':
        publish(repo, os.environ['ADDON'], os.environ['RELEASE_SHA'], run_id, Path('dist'))
    else:
        index_release(repo, os.environ['ADDON'], os.environ['RELEASE_SHA'], run_id)


if __name__ == '__main__':
    main()
