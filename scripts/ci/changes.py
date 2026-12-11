#!/usr/bin/env python3
"""Select tests by ownership and releases by committed version changes."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[2]
CHECK_PLATFORMS = {
    'x86_64-unknown-linux-gnu': 'linux_amd64',
    'x86_64-unknown-linux-musl': 'linux_amd64',
    'aarch64-unknown-linux-gnu': 'linux_arm64',
    'aarch64-unknown-linux-musl': 'linux_arm64',
    'x86_64-apple-darwin': 'macos_amd64',
    'aarch64-apple-darwin': 'macos_arm64',
}
sys.path.insert(0, str(ROOT / 'scripts/release'))
from addon_release import build_matrix, stable
from addon_index import check_metadata, validate_source


def projects(root):
    result = {'editor': root / 'Cargo.toml'}
    result.update({p.parent.name: p for p in (root / 'crates').glob('*/Cargo.toml')})
    result.update({p.parent.name: p for p in (root / 'addons').glob('*/Cargo.toml')})
    return result


def local_dependencies(manifest):
    data = tomllib.loads(manifest.read_text())
    tables = [data.get(name, {}) for name in ('dependencies', 'build-dependencies', 'dev-dependencies')]
    for target in data.get('target', {}).values():
        tables += [target.get(name, {}) for name in ('dependencies', 'build-dependencies', 'dev-dependencies')]
    return {(manifest.parent / dep['path'] / 'Cargo.toml').resolve()
            for table in tables for dep in table.values() if isinstance(dep, dict) and 'path' in dep}


def select(paths, root=ROOT):
    manifests = projects(root)
    affected, tooling = set(), False
    for path in paths:
        p = Path(path)
        # Skills and other embedded addon resources are executable inputs too.
        if path.startswith('addons/'):
            component = p.parts[1] if len(p.parts) > 1 else ''
            if component in manifests and p.name != 'README.md':
                affected.add(component)
        elif path.startswith('crates/'):
            if p.name != 'README.md':
                affected.update(manifests)
        elif path.startswith(('src/', 'tests/', 'assets/')) or path in ('Cargo.toml', 'Cargo.lock', 'build.rs'):
            affected.add('editor')
        elif p.suffix == '.md' or path.startswith('ui-mocks/'):
            continue
        elif path == 'addons.json' or path.startswith(('scripts/ci/', 'scripts/release/')):
            tooling = True
        else:
            affected.update(manifests)
            tooling = True
    # Addons can share a Cargo library supplied by another addon.
    pending = {manifests[component].resolve() for component in affected}
    for component, manifest in manifests.items():
        if component in affected:
            continue
        dependencies = local_dependencies(manifest)
        visited = set()
        while dependencies:
            dependency = dependencies.pop()
            if dependency in pending:
                affected.add(component)
                break
            if dependency not in visited and dependency.is_file():
                visited.add(dependency)
                dependencies.update(local_dependencies(dependency))
    return sorted(affected), tooling


def git(root, *args):
    return subprocess.check_output(['git', *args], cwd=root, text=True).strip()


def changed_paths(base, head='HEAD', merge_base=False, root=ROOT):
    if not base.strip('0'):
        return git(root, 'ls-tree', '-r', '--name-only', head).splitlines()
    if merge_base:
        base = git(root, 'merge-base', base, head)
    else:
        subprocess.run(['git', 'merge-base', '--is-ancestor', base, head], cwd=root, check=True, capture_output=True)
    return [p for p in subprocess.check_output(['git', 'diff', '--name-only', '--no-renames', '-z', base, head], cwd=root).decode().split('\0') if p]


def previous_version(root, base, path):
    if not base.strip('0'):
        return None
    git(root, 'rev-parse', '--verify', f'{base}^{{commit}}')
    present = subprocess.run(['git', 'cat-file', '-e', f'{base}:{path}'], cwd=root, capture_output=True)
    if present.returncode:
        return None
    data = tomllib.loads(git(root, 'show', f'{base}:{path}'))
    return data['package']['version'] if path.endswith('Cargo.toml') else data['version']


def release_changes(base, head='HEAD', root=ROOT):
    # Read the checked-out head, not a mutable remote branch.
    if git(root, 'rev-parse', head) != git(root, 'rev-parse', 'HEAD'):
        raise ValueError('Release selection requires the checked-out source SHA')
    paths = changed_paths(base, head, root=root)
    releases = []
    for component, manifest_path in projects(root).items():
        if manifest_path.parent.parent == root / 'crates':
            continue
        relative = str(manifest_path.relative_to(root))
        addon = component != 'editor'
        addon_path = str(manifest_path.with_name('addon.toml').relative_to(root))
        watched = (relative, addon_path) if addon else (relative,)
        if not any(path in paths for path in watched):
            continue
        package = tomllib.loads(manifest_path.read_text())['package']
        current = package['version']
        stable(current)
        old = previous_version(root, base, relative)
        if old is not None and stable(current) < stable(old):
            raise ValueError(f'{component}: version must not decrease ({old} -> {current})')
        lock = tomllib.loads(manifest_path.with_name('Cargo.lock').read_text())['package']
        local = [p for p in lock if p['name'] == package['name'] and 'source' not in p]
        if len(local) != 1 or local[0]['version'] != current:
            raise ValueError(f'{component}: committed manifest and local lockfile versions differ')
        if addon:
            definition = tomllib.loads(manifest_path.with_name('addon.toml').read_text())
            check_metadata(manifest_path.with_name('addon.toml'), definition)
            previous_addon = previous_version(root, base, addon_path)
            if previous_addon != old:
                raise ValueError(f'{component}: previous Cargo/addon versions differ')
        if old != current:
            releases.append({'component': component, 'version': current, 'kind': 'addon' if addon else 'editor',
                             'tag': f'addon_{component}_{current}' if addon else f'v{current}'})
    return releases


def plan(base, head='HEAD', main=False, merge_base=False, root=ROOT):
    try:
        paths = changed_paths(base, head, merge_base, root)
        affected, tooling = select(paths, root)
    except (ValueError, subprocess.CalledProcessError):
        if main:
            raise ValueError('Cannot establish main push range; refusing release selection')
        paths, affected, tooling = [], sorted(projects(root)), True
    releases = release_changes(base, head, root) if main else []
    releasing = {r['component']: r for r in releases}
    affected = sorted(set(affected) | releasing.keys())
    matrix = []
    manifests = projects(root)
    for component in affected:
        manifest = manifests[component]
        definition = tomllib.loads(manifest.with_name('addon.toml').read_text()) if component != 'editor' and manifest.parent.parent == root / 'addons' else {}
        kind = 'editor' if component == 'editor' else 'addon' if definition else 'crate'
        for target in build_matrix(definition)['include']:
            matrix.append(dict(target, component=component, kind=kind, release=component in releasing,
                               tag=releasing.get(component, {}).get('tag', '')))
    container = 'editor' in affected and any(p.startswith(('src/dev_container/', 'src/addons/container', 'crates/addon-support/src/container')) for p in paths)
    result = {'matrix': {'include': matrix}, 'has_checks': bool(matrix), 'tooling': tooling,
              'releases': {'include': releases}, 'has_releases': bool(releases), 'container': container}
    grouped = {platform: [] for platform in dict.fromkeys(CHECK_PLATFORMS.values())}
    for row in matrix:
        grouped[CHECK_PLATFORMS[row['target']]].append(row)
    for platform, rows in grouped.items():
        result[f'{platform}_matrix'] = {'include': rows}
        result[f'has_{platform}_checks'] = bool(rows)
    return result


def emit(result):
    if os.environ.get('GITHUB_OUTPUT'):
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            for key, value in result.items():
                output.write(f'{key}={json.dumps(value)}\n')
    print(json.dumps(result, indent=2))
    if os.environ.get('GITHUB_STEP_SUMMARY'):
        with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as output:
            output.write('### Selected tests and version-driven releases\n\n```json\n' + json.dumps(result, indent=2) + '\n```\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--base', required=True)
    parser.add_argument('--head', default='HEAD')
    parser.add_argument('--merge-base', action='store_true')
    parser.add_argument('--main', action='store_true')
    args = parser.parse_args()
    validate_source(ROOT)
    emit(plan(args.base, args.head, args.main, args.merge_base))


if __name__ == '__main__':
    main()
