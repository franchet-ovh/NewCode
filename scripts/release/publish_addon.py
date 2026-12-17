"""Shared addon release validation, reservation, and packaging."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from addon_release import release_targets, manifests, package_addons, index_name, digest, archive_name
from addon_index import load, record, check_metadata, ensure_plan
from github_api import gh, api

ROOT = Path(__file__).resolve().parents[2]


def definition(addon):
    for item in manifests(ROOT):
        if item[1]['id'] == addon:
            return item
    raise ValueError(f'Unknown addon: {addon}')


def check(addon, tag=None):
    path, manifest = definition(addon)
    check_metadata(path, manifest)
    item = record(ensure_plan(load(ROOT), manifest), addon, manifest['version'])
    if item['status'] not in ('planned', 'published') or any(
            item[key] != manifest[key] for key in ('version', 'protocol', 'editor_version_req')):
        raise ValueError('Addon is not a matching committed release plan')
    if tag is not None and tag != item['release']:
        raise ValueError('Tag does not match committed addon version')
    return manifest, item


def tag_sha(repo, tag):
    ref = api(repo, f'git/ref/tags/{tag}', missing=True)
    if ref is None:
        return None
    obj = ref['object']
    for _ in range(5):
        if obj['type'] == 'commit' and re.fullmatch(r'[0-9a-f]{40}', obj['sha']):
            return obj['sha']
        if obj['type'] != 'tag':
            break
        obj = api(repo, f"git/tags/{obj['sha']}")['object']
    raise ValueError('Addon tag must resolve to a commit')


def fingerprint(addon, sha):
    """Hash build inputs, including transitive local Cargo dependencies."""
    from sys import path
    path.insert(0, str(ROOT / 'scripts/ci'))
    from changes import projects, local_dependencies
    available = projects(ROOT)
    selected = {addon}
    while True:
        previous = selected.copy()
        for key in list(selected):
            manifest = available[key]
            for dependency in local_dependencies(manifest):
                selected.update(k for k, p in available.items() if p.resolve() == dependency)
        if selected == previous:
            break
    inputs = [str(available[k].parent.relative_to(ROOT)) for k in sorted(selected)]
    inputs += ['scripts/addons.py', 'scripts/install-zig.py', 'scripts/safe_archive.py', 'scripts/release', 'LICENSE', 'THIRD_PARTY_NOTICES.txt', '.github/actions/component-checks', 'scripts/ci', '.github/workflows/test.yml', '.github/workflows/component-checks.yml', '.github/workflows/platform-publish.yml']
    tree = subprocess.check_output(['git', 'ls-tree', '-r', sha, '--', *inputs], cwd=ROOT)
    # README edits do not change addon executables or release assets.
    tree = b'\n'.join(line for line in tree.splitlines() if not line.endswith(b'.md'))
    return hashlib.sha256(tree).hexdigest()


def reserve(addon, sha):
    _, item = check(addon)
    repo = os.environ['GH_REPO']
    tag = item['release']
    content = f'Addon inputs: {fingerprint(addon, sha)}'
    release = api(repo, f'releases/tags/{tag}', missing=True)
    existing_sha = tag_sha(repo, tag)
    if release is not None:
        if existing_sha is None or content not in (release.get('body') or '').splitlines():
            raise ValueError(f'{tag} already exists with different inputs; rerun its original workflow or prepare a newer version')
        subprocess.run(['git', 'merge-base', '--is-ancestor', existing_sha, 'origin/main'], cwd=ROOT, check=True)
        if fingerprint(addon, existing_sha) != fingerprint(addon, sha):
            raise ValueError('Reserved addon tag inputs differ from the requested source')
        return tag, not release['draft'], existing_sha
    if item['status'] != 'planned':
        raise ValueError('Published index version has no corresponding GitHub release')
    if existing_sha is not None and existing_sha != sha:
        raise ValueError('Existing addon tag points to another source commit')
    body = f'Addon source: {sha}\n{content}\n\nIndependent addon release. See addons.json for supported editor versions.\n'
    gh('release', 'create', tag, '--repo', repo, '--target', sha, '--draft', '--title', tag,
       '--notes', body, '--latest=false')
    return tag, False, sha


def finalize(addon, tag, directory):
    _, manifest = definition(addon)
    packages = []
    expected = set()
    for target in release_targets(manifest):
        name = index_name(target)
        expected.add(name)
        catalog = json.loads((directory / name).read_text())
        if catalog['schema'] != 2 or catalog['release'] != tag or len(catalog['packages']) != 1:
            raise ValueError('Invalid per-platform catalog')
        p = catalog['packages'][0]
        archive = archive_name(tag, target, addon)
        if any(p[key] != manifest[key] for key in ('id', 'version', 'protocol', 'editor_version_req')) or p['target'] != target or p['archive'] != archive:
            raise ValueError('Addon catalog identity mismatch')
        file = directory / archive
        if p['size'] != file.stat().st_size or p['sha256'] != digest(file):
            raise ValueError('Addon archive checksum mismatch')
        expected.add(archive)
        packages.append(p)
    if {p.name for p in directory.iterdir()} - {'addons.json', 'SHA256SUMS'} != expected:
        raise ValueError('Unexpected or missing addon assets')
    (directory / 'addons.json').write_text(json.dumps({'schema': 2, 'release': tag, 'packages': packages}, indent=2) + '\n')
    expected.add('addons.json')
    (directory / 'SHA256SUMS').write_text(''.join(f'{digest(directory / name)}  {name}\n' for name in sorted(expected)))


def package(addon, tag, target):
    """Verify and package one tested addon target."""
    from package import verify_adhoc, verify_binary
    manifest, _ = check(addon, tag)
    directory = ROOT / 'target' / target / 'release'
    executable = directory / 'addons' / addon / manifest['executable']
    if target.endswith('-apple-darwin'):
        subprocess.run(['rcodesign', 'sign', str(executable)], check=True)
        verify_adhoc(executable)
    verify_binary(executable, target,
                  Path(manifest['executable']).name, manifest['version'])
    # Cargo runs publisher tools on Linux even when the release is Mach-O.
    host = next(line.split(': ', 1)[1] for line in subprocess.check_output(
        ['rustc', '-vV'], text=True).splitlines() if line.startswith('host: '))
    sdk = str(ROOT / 'crates/addon-sdk/Cargo.toml')
    subprocess.run(['cargo', 'build', '--locked', '--manifest-path', sdk, '--examples',
                    '--target-dir', str(ROOT / 'target'), '--target', host], check=True, cwd=ROOT)
    tools = ROOT / 'target' / host / 'debug/examples'
    catalog = package_addons(directory, ROOT / 'dist', tag, target, ROOT, [addon],
                             inspector=tools / 'inspect-addon')
    subprocess.run([str(tools / 'validate-catalog')],
                   input=json.dumps(catalog), text=True, check=True, cwd=ROOT)
