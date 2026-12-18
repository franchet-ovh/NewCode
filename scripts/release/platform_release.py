"""Append immutable, verified architecture assets to a version's shared release."""
import json
import os
from pathlib import Path
import re
import tempfile

from addon_release import (RELEASE_TARGETS, MACOS_TARGETS, release_targets, archive_name,
                           index_name, digest, TARGETS)
from github_api import api, gh, GitHubError
from addon_index import validate_packages
from package import asset_name

PLATFORMS = {
    'linux-amd64': ('x86_64-unknown-linux-gnu', 'x86_64-unknown-linux-musl'),
    'linux-arm64': ('aarch64-unknown-linux-gnu', 'aarch64-unknown-linux-musl'),
    'macos-amd64': ('x86_64-apple-darwin',),
    'macos-arm64': ('aarch64-apple-darwin',),
}


def targets(component, manifest, platform):
    allowed = RELEASE_TARGETS + MACOS_TARGETS if component == 'editor' else release_targets(manifest)
    return [t for t in PLATFORMS[platform] if t in allowed]


def catalog(component, manifest, tag, directory, platform):
    packages = []
    expected = set()
    for target in targets(component, manifest, platform):
        name = index_name(target)
        archive = archive_name(tag, target, component)
        if (directory / name).is_symlink():
            raise ValueError('Architecture catalogs must be regular files')
        data = json.loads((directory / name).read_text())
        if data['schema'] != 2 or data['release'] != tag or len(data['packages']) != 1:
            raise ValueError('Invalid architecture catalog')
        package = data['packages'][0]
        if (any(package[k] != manifest[k] for k in ('id', 'version', 'protocol', 'editor_version_req'))
                or package['target'] != target or package['archive'] != archive):
            raise ValueError('Architecture catalog identity mismatch')
        file = directory / archive
        if (not file.is_file() or file.is_symlink() or file.stat().st_size != package['size']
                or digest(file) != package['sha256']):
            raise ValueError('Architecture archive checksum mismatch')
        packages.append(package)
        expected.update((name, archive))
    validate_packages(component, dict(manifest, release=tag, packages=packages))
    return {'schema': 2, 'release': tag, 'packages': packages}, expected


def prepare(component, manifest, tag, directory, platform):
    if component == 'editor':
        selected = targets(component, manifest, platform)
        expected = {asset_name(tag, t) for t in selected}
        for name in expected:
            file = directory / name
            if not file.is_file() or file.is_symlink() or not file.stat().st_size:
                raise ValueError('Invalid editor architecture asset')
    else:
        _, expected = catalog(component, manifest, tag, directory, platform)
    checksum = f'SHA256SUMS-{platform}'
    if (directory / checksum).is_symlink():
        raise ValueError('Architecture checksum must be a regular file')
    if {p.name for p in directory.iterdir()} - {checksum} != expected:
        raise ValueError('Unexpected or missing architecture assets')
    (directory / checksum).write_text(''.join(f'{digest(directory / name)}  {name}\n' for name in sorted(expected)))
    return [directory / checksum] + [directory / name for name in sorted(expected)]


def assets(repo, tag, *, release_id=None):
    endpoint = f'releases/tags/{tag}' if release_id is None else f'releases/{release_id}'
    release = api(repo, endpoint)
    result = {}
    for item in release['assets']:
        if item['name'] in result:
            raise ValueError('Duplicate release asset names')
        result[item['name']] = item
    return result


def download(repo, tag, name, directory):
    gh('release', 'download', tag, '--repo', repo, '--pattern', name, '--dir', str(directory))
    return directory / name


def upload(repo, tag, file, *, release_id=None):
    """Never clobber: another publisher/retry may already have stored these bytes."""
    existing = assets(repo, tag, release_id=release_id).get(file.name)
    if existing is None:
        try:
            gh('release', 'upload', tag, str(file), '--repo', repo)
            return
        except GitHubError:
            existing = assets(repo, tag, release_id=release_id).get(file.name)
            if existing is None:
                raise
    if existing['size'] != file.stat().st_size:
        raise ValueError(f'Published asset differs: {file.name}')
    with tempfile.TemporaryDirectory() as temporary:
        saved = download(repo, tag, file.name, Path(temporary))
        if digest(saved) != digest(file):
            raise ValueError(f'Published asset differs: {file.name}')


def reserve(component, sha, repo, tag, publisher):
    existing = publisher.publish_addon.tag_sha(repo, tag)
    if existing is None:
        try:
            api(repo, 'git/refs', {'ref': f'refs/tags/{tag}', 'sha': sha})
        except GitHubError:
            if publisher.publish_addon.tag_sha(repo, tag) != sha:
                raise
    elif existing != sha:
        raise ValueError('Release tag belongs to another tested source; bump the version')

    def attempt():
        if component == 'editor':
            publisher.reserve_editor(repo, tag, sha)
        else:
            _, _, reserved = publisher.publish_addon.reserve(component, sha)
            if reserved != sha:
                raise ValueError('Addon tag belongs to another tested source')
    try:
        attempt()
    except GitHubError:
        # Parallel architectures may both observe a missing release before one creates it.
        if api(repo, f'releases/tags/{tag}', missing=True) is None:
            raise
        attempt()


def complete_legacy_assets(component, manifest, repo, tag, publisher):
    """Only create deterministic shared manifests once their entire input set exists."""
    known = assets(repo, tag)
    with tempfile.TemporaryDirectory() as temporary:
        directory = Path(temporary)
        if component == 'editor':
            for group, name in ((RELEASE_TARGETS, 'SHA256SUMS'), (MACOS_TARGETS, 'SHA256SUMS-macos')):
                checksums = [f'SHA256SUMS-{TARGETS[t][0]}' for t in group]
                if not all(asset_name(tag, t) in known for t in group) or not all(n in known for n in checksums):
                    continue
                lines = []
                for target, checksum in zip(group, checksums):
                    content = download(repo, tag, checksum, directory).read_text()
                    expected = asset_name(tag, target)
                    if not re.fullmatch(r'[0-9a-f]{64}  ' + re.escape(expected) + r'\n', content):
                        raise ValueError('Invalid editor architecture checksum')
                    lines.append(content)
                file = directory / name
                file.write_text(''.join(sorted(lines, key=lambda line: line.split('  ', 1)[1])))
                upload(repo, tag, file)
        else:
            required = [name for t in release_targets(manifest)
                        for name in (index_name(t), archive_name(tag, t, component))]
            if not all(name in known for name in required):
                return
            for name in required:
                download(repo, tag, name, directory)
            publisher.publish_addon.finalize(component, tag, directory)
            for name in ('addons.json', 'SHA256SUMS'):
                upload(repo, tag, directory / name)


def publish(component, sha, directory, platform, publisher):
    publisher.source(sha)
    manifest, tag = publisher.definition(component)
    repo = os.environ['GH_REPO']
    files = prepare(component, manifest, tag, directory, platform)
    if component == 'editor':
        publisher.validate_versions(tag, publisher.ROOT)
    reserve(component, sha, repo, tag, publisher)
    for file in files:
        upload(repo, tag, file)
    release = api(repo, f'releases/tags/{tag}')
    if release['draft']:
        gh('release', 'edit', tag, '--repo', repo, '--draft=false', '--latest=false')
    if component == 'editor':
        publisher.repair_latest(repo)
    complete_legacy_assets(component, manifest, repo, tag, publisher)
