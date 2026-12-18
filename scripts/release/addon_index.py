"""Repository addon registry: release intent, history, and verified download metadata."""
import argparse
import base64
import copy
import json
import os
from pathlib import Path
import random
import re
import subprocess
import time
import tomllib

from addon_release import release_targets, CONTAINER_TARGETS, manifests, stable, require_editor_compatibility, RELEASE_TARGETS, MACOS_TARGETS
from github_api import api, gh, GitHubError

ROOT = Path(__file__).resolve().parents[2]
STATES = {'planned', 'published', 'reserved'}
INDEX_WRITE_ATTEMPTS = 12


def encode(index):
    validate(index)
    result = copy.deepcopy(index)
    result['addons'].sort(key=lambda addon: addon['id'])
    for addon in result['addons']:
        addon['versions'].sort(key=lambda version: stable(version['version']), reverse=True)
        for version in addon['versions']:
            version['packages'].sort(key=lambda package: package['target'])
    return json.dumps(result, indent=2) + '\n'


def validate(index):
    if index.get('schema') != 1 or not isinstance(index.get('addons'), list):
        raise ValueError('Unsupported addon index schema')
    ids = set()
    for addon in index['addons']:
        addon_id = addon['id']
        if not re.fullmatch(r'[A-Za-z0-9_-]+', addon_id) or addon_id in ids or addon['path'] != f'addons/{addon_id}':
            raise ValueError('Invalid or duplicate addon index identity/path')
        ids.add(addon_id)
        versions = set()
        for version in addon['versions']:
            stable(version['version'])
            if version['version'] in versions or version['release'] != f"addon_{addon_id}_{version['version']}" or version['status'] not in STATES:
                raise ValueError('Invalid or duplicate addon index version')
            versions.add(version['version'])
            if 'expected_targets' in version:
                expected = version['expected_targets']
                if (not isinstance(expected, list) or not expected or len(set(expected)) != len(expected)
                        or not set(expected).issubset(set(RELEASE_TARGETS + MACOS_TARGETS + CONTAINER_TARGETS))
                        or any(p['target'] not in expected for p in version['packages'])):
                    raise ValueError('Invalid incremental release targets')
            if 'detached_source' in version:
                sha = version['detached_source']
                if not isinstance(sha, str) or not re.fullmatch(r'[0-9a-f]{40}', sha) or 'expected_targets' not in version:
                    raise ValueError('Invalid detached addon release source')
                if version['status'] == 'published' and {p['target'] for p in version['packages']} != set(version['expected_targets']):
                    raise ValueError('Detached addon release must have all configured packages')
            if version['status'] == 'published':
                validate_packages(addon_id, version)
            elif version['packages']:
                raise ValueError('Unpublished addon versions must not advertise packages')
            if version['status'] == 'planned':
                require_editor_compatibility(dict(version, id=addon_id))
                if type(version['protocol']) is not int or version['protocol'] < 1:
                    raise ValueError('Invalid addon protocol')
    return index


def validate_packages(addon_id, version):
    packages = version['packages']
    if not packages:
        raise ValueError('Published addon version has no verified packages')
    targets = set()
    for package in packages:
        if any(package[key] != expected for key, expected in (
                ('id', addon_id), ('version', version['version']),
                ('protocol', version['protocol']), ('editor_version_req', version['editor_version_req']))):
            raise ValueError('Addon index and package identity/compatibility differ')
        require_editor_compatibility(package)
        if (not isinstance(package['name'], str) or not package['name'] or
                type(package['protocol']) is not int or package['protocol'] < 1 or
                not isinstance(package['target'], str) or not package['target'] or package['target'] in targets or
                not re.fullmatch(r'[^./\\][^/\\]*\.tar\.gz', package['archive']) or
                type(package['size']) is not int or not 0 < package['size'] <= 256 * 1024 * 1024 or
                not re.fullmatch(r'[0-9a-fA-F]{64}', package['sha256']) or
                package.get('source_release', version['release']) != version['release']):
            raise ValueError('Invalid addon package metadata')
        targets.add(package['target'])


def entry(index, addon_id):
    for addon in index['addons']:
        if addon['id'] == addon_id:
            return addon
    raise ValueError(f'Unknown indexed addon: {addon_id}')


def record(index, addon_id, version):
    for item in entry(index, addon_id)['versions']:
        if item['version'] == version:
            return item
    raise ValueError(f'Addon {addon_id} version {version} is not indexed')


def planned(manifest):
    return {'version': manifest['version'], 'release': f"addon_{manifest['id']}_{manifest['version']}",
            'status': 'planned', 'protocol': manifest['protocol'],
            'editor_version_req': require_editor_compatibility(manifest), 'packages': []}


def load(root=ROOT):
    return validate(json.loads((root / 'addons.json').read_text()))


def remote(repo, ref='main'):
    file = api(repo, f'contents/addons.json?ref={ref}')
    if file.get('encoding') == 'none':
        # GitHub omits inline content above 1 MB. Read the same blob even if
        # the branch moves between these requests.
        text = gh('api', f"repos/{repo}/git/blobs/{file['sha']}",
                  '-H', 'Accept: application/vnd.github.raw+json')
    else:
        text = base64.b64decode(file['content'])
    return validate(json.loads(text)), file['sha']


def validate_source(root=ROOT, index=None):
    index = load(root) if index is None else validate(index)
    definitions = {manifest['id']: (path, manifest) for path, manifest in manifests(root)}
    for path, manifest in definitions.values():
        check_metadata(path, manifest)
    selected = []
    for addon in index['addons']:
        for version in addon['versions']:
            if version['status'] != 'planned':
                continue
            if 'detached_source' in version:
                continue
            if addon['id'] not in definitions:
                raise ValueError(f"Planned addon has no source: {addon['id']}")
            path, manifest = definitions[addon['id']]
            # A TOML-only bump may supersede an earlier plan; publishing prepares
            # its new index entry atomically after tests, not during branch CI.
            if stable(version['version']) < stable(manifest['version']):
                continue
            if any(version[key] != manifest[key] for key in ('version', 'protocol', 'editor_version_req')):
                raise ValueError(f"Planned addon differs from committed manifest: {addon['id']}")
            selected.append(addon['id'])
    return sorted(selected)


def ensure_plan(index, manifest):
    """Derive release intent from validated source without altering existing history."""
    result = copy.deepcopy(validate(index))
    try:
        addon = entry(result, manifest['id'])
    except ValueError:
        addon = {'id': manifest['id'], 'path': f"addons/{manifest['id']}", 'versions': []}
        result['addons'].append(addon)
    expected = planned(manifest)
    for item in addon['versions']:
        if item['version'] == manifest['version']:
            if item['status'] not in ('planned', 'published') or any(item[k] != expected[k] for k in ('release', 'protocol', 'editor_version_req')):
                raise ValueError('Addon is not a matching committed release plan')
            return result
    if any(stable(manifest['version']) <= stable(v['version']) for v in addon['versions']):
        raise ValueError('Release version was superseded; prepare a newer version')
    for item in addon['versions']:
        if item['status'] == 'planned':
            item['status'] = 'reserved'
    addon['versions'].append(expected)
    validate(result)
    return result


def ensure_remote_plan(repo, manifest, incremental=False, *, detached_source=None):
    for attempt in range(INDEX_WRITE_ATTEMPTS):
        index, blob_sha = remote(repo)
        updated = ensure_plan(index, manifest)
        item = record(updated, manifest['id'], manifest['version'])
        if updated == index and item.get('detached_source') != detached_source:
            raise ValueError('Addon version is already planned for another release source')
        if detached_source is not None:
            item['detached_source'] = detached_source
        if incremental:
            expected = sorted(release_targets(manifest))
            if item.get('expected_targets', expected) != expected:
                raise ValueError('Incremental release targets differ from the original plan')
            if item['status'] == 'published' and 'expected_targets' not in item:
                raise ValueError('Historical published releases cannot gain targets')
            item['expected_targets'] = expected
        if updated == index:
            return
        body = {'message': f"chore: plan addon_{manifest['id']}_{manifest['version']}",
                'branch': 'main', 'sha': blob_sha,
                'content': base64.b64encode(encode(updated).encode()).decode()}
        try:
            gh('api', f'repos/{repo}/contents/addons.json', '--method', 'PUT', '--input', '-', input_data=json.dumps(body))
            return
        except GitHubError as error:
            if error.status != 409 or attempt == INDEX_WRITE_ATTEMPTS - 1:
                raise
            time.sleep(min(2 ** attempt, 10) + random.random())


def check_metadata(path, manifest):
    require_editor_compatibility(manifest)
    stable(manifest['version'])
    project = tomllib.loads(path.with_name('Cargo.toml').read_text())['package']
    packages = tomllib.loads(path.with_name('Cargo.lock').read_text())['package']
    local = [p for p in packages if p['name'] == project['name'] and 'source' not in p]
    if project['version'] != manifest['version'] or len(local) != 1 or local[0]['version'] != manifest['version']:
        raise ValueError('Committed addon manifest, Cargo package, and lockfile versions differ')


def validate_transition(before, after, *, allow_removals=False):
    """Validate release history and allow version removals on protected main pushes."""
    validate(before)
    validate(after)
    old_ids = {addon['id'] for addon in before['addons']}
    for addon in after['addons']:
        if addon['id'] not in old_ids and any(v['status'] != 'planned' for v in addon['versions']):
            raise ValueError('New addons must start with planned releases')
    for old_addon in before['addons']:
        try:
            new_addon = entry(after, old_addon['id'])
        except ValueError as error:
            raise ValueError('Addon version history cannot be removed') from error
        new_versions = {v['version'] for v in new_addon['versions']}
        for old in old_addon['versions']:
            if allow_removals and old['version'] not in new_versions:
                continue
            try:
                new = record(after, old_addon['id'], old['version'])
            except ValueError as error:
                raise ValueError('Addon version history cannot be removed') from error
            if old == new:
                continue
            if 'expected_targets' in old:
                if set(old) != set(new) or any(old[k] != new.get(k) for k in old if k not in ('status', 'packages')):
                    raise ValueError('Incremental release metadata is immutable')
                if old['status'] == 'published':
                    preserved = {p['target']: p for p in new['packages']}
                    if new['status'] != 'published' or any(preserved.get(p['target']) != p for p in old['packages']):
                        raise ValueError('Published packages cannot be removed or replaced')
                    continue
            if old['status'] == new['status'] == 'planned' and 'expected_targets' not in old:
                if old == {k: v for k, v in new.items() if k != 'expected_targets'}:
                    continue
            if old['status'] != 'planned' or new['status'] not in ('published', 'reserved') or any(
                    old[key] != new[key] for key in ('version', 'release', 'protocol', 'editor_version_req')):
                raise ValueError('Existing addon version records are immutable except publication or retirement of a plan')
        old_versions = {v['version'] for v in old_addon['versions']}
        for new in new_addon['versions']:
            if new['version'] not in old_versions and (new['status'] != 'planned' or
                    any(stable(new['version']) <= stable(v) for v in old_versions)):
                raise ValueError('New addon releases must be planned above every indexed version')


def validate_history(index, base, merge_base=False, root=ROOT, *, allow_removals=False):
    if merge_base:
        # A branch need not contain index registrations made on main since it
        # diverged. Validate its own changes, just like affected-project selection.
        base = subprocess.check_output(['git', 'merge-base', base, 'HEAD'], cwd=root, text=True).strip()
    # Bootstrap can introduce the index once; subsequent revisions preserve history.
    exists = subprocess.run(['git', 'cat-file', '-e', f'{base}:addons.json'], cwd=root, capture_output=True)
    if exists.returncode == 0:
        before = json.loads(subprocess.check_output(['git', 'show', f'{base}:addons.json'], cwd=root))
        validate_transition(before, index, allow_removals=allow_removals)


def register(index, addon_id, tag, catalog):
    """Merge one verified release without overwriting newer plans or other addons."""
    result = copy.deepcopy(index)
    version = tag.removeprefix(f'addon_{addon_id}_')
    item = record(result, addon_id, version)
    if item['release'] != tag or item['status'] not in ('planned', 'published') or catalog['schema'] != 2 or catalog['release'] != tag:
        raise ValueError('Release is not a matching planned/published index entry')
    if 'expected_targets' in item:
        packages = {p['target']: p for p in item['packages']}
        incoming = catalog['packages']
        if not incoming or len({p['target'] for p in incoming}) != len(incoming):
            raise ValueError('Expected unique verified incremental packages')
        if 'detached_source' in item and {p['target'] for p in incoming} != set(item['expected_targets']):
            raise ValueError('Detached addon release must register all configured packages together')
        for package in incoming:
            target = package['target']
            if target not in item['expected_targets'] or (target in packages and packages[target] != package):
                raise ValueError('Published packages cannot be replaced or unexpected targets added')
            packages[target] = package
        item.update(status='published', packages=sorted(packages.values(), key=lambda p: p['target']))
        validate(result)
        return result
    source = ROOT / 'addons' / addon_id / 'addon.toml'
    definition = tomllib.loads(source.read_text()) if source.is_file() else {}
    targets = {p['target'] for p in catalog['packages']}
    # Already published history is immutable, including pre-macOS releases.
    if item['status'] == 'published':
        expected = {p['target'] for p in item['packages']}
    elif definition.get('version') == version:
        expected = release_targets(definition)
    else:
        # Older plans can still be registered by their original release tooling.
        expected = RELEASE_TARGETS
        if targets.intersection(MACOS_TARGETS):
            expected += MACOS_TARGETS
        if targets.intersection(CONTAINER_TARGETS):
            expected += CONTAINER_TARGETS
    if {p['target'] for p in catalog['packages']} != set(expected):
        raise ValueError('All native release targets and any required container targets must be published before indexing')
    updated = dict(item, status='published', packages=sorted(catalog['packages'], key=lambda package: package['target']))
    validate_packages(addon_id, updated)
    if item['status'] == 'published' and item != updated:
        raise ValueError('Published index packages cannot be replaced')
    item.update(updated)
    validate(result)
    return result


def update_remote(repo, addon_id, tag, catalog=None):
    release = api(repo, f'releases/tags/{tag}')
    if release['draft'] or release['prerelease']:
        raise ValueError('Cannot index an unpublished release')
    # Read only the known release asset, never the repository release list.
    if catalog is None:
        catalog = json.loads(gh('release', 'download', tag, '--repo', repo, '--pattern', 'addons.json', '--output', '-'))
    for attempt in range(INDEX_WRITE_ATTEMPTS):
        index, blob_sha = remote(repo)
        updated = register(index, addon_id, tag, catalog)
        if updated == index:
            return
        body = {'message': f'chore: index {tag}', 'branch': 'main', 'sha': blob_sha,
                'content': base64.b64encode(encode(updated).encode()).decode()}
        try:
            gh('api', f'repos/{repo}/contents/addons.json', '--method', 'PUT', '--input', '-', input_data=json.dumps(body))
            return
        except GitHubError as error:
            if error.status != 409 or attempt == INDEX_WRITE_ATTEMPTS - 1:
                raise
            time.sleep(min(2 ** attempt, 10) + random.random())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=['check', 'select', 'register'])
    parser.add_argument('--base', help='Validate history against this Git revision')
    parser.add_argument('--merge-base', action='store_true',
                        help='Compare branch history with its common ancestor with --base')
    parser.add_argument('--allow-removals', action='store_true',
                        help='Allow version removals when validating a protected main push')
    parser.add_argument('--addon')
    parser.add_argument('--tag')
    args = parser.parse_args()
    if args.merge_base and not args.base:
        parser.error('--merge-base requires --base')
    if args.allow_removals and (not args.base or args.merge_base or args.command == 'register'):
        parser.error('--allow-removals requires a direct history check with --base')
    if args.command == 'register':
        if not args.addon or not args.tag:
            parser.error('register requires --addon and --tag')
        update_remote(os.environ['GH_REPO'], args.addon, args.tag)
        return
    index = load()
    selected = validate_source(index=index)
    if args.base:
        validate_history(index, args.base, args.merge_base, allow_removals=args.allow_removals)
    if args.command == 'select':
        if os.environ.get('GITHUB_OUTPUT'):
            with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
                output.write(f'addons={json.dumps(selected)}\n')
        print(json.dumps(selected))
    else:
        print('Addon index and committed release metadata are valid')


if __name__ == '__main__':
    main()
