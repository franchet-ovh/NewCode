"""Independent architecture publication, immutable retries, and concurrent registration."""
import base64
import copy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import addon_index as registry
import platform_release as platform
import publish_release as publisher
from addon_release import archive_name, index_name, digest, release_targets
from github_api import GitHubError
from package import asset_name

SHA = 'a' * 40
REPO = 'owner/repo'
MANIFEST = {'id': 'fixture', 'name': 'Fixture', 'version': '1.0.0', 'protocol': 1,
            'editor_version_req': '>=1.0.0, <2.0.0', 'execution': 'workspace'}


def index():
    return {'schema': 1, 'addons': [{'id': 'fixture', 'path': 'addons/fixture',
            'versions': [dict(registry.planned(MANIFEST), expected_targets=sorted(release_targets(MANIFEST)))]}]}


def addon_files(directory, group, manifest=MANIFEST):
    packages = []
    tag = 'addon_fixture_1.0.0'
    for target in platform.targets('fixture', manifest, group):
        name = archive_name(tag, target, 'fixture')
        (directory / name).write_bytes(target.encode())
        package = {k: manifest[k] for k in ('id', 'name', 'version', 'protocol', 'editor_version_req')}
        package.update(target=target, archive=name, size=(directory / name).stat().st_size,
                       sha256=digest(directory / name))
        (directory / index_name(target)).write_text(json.dumps({'schema': 2, 'release': tag, 'packages': [package]}))
        packages.append(package)
    return {'schema': 2, 'release': tag, 'packages': packages}


class Remote:
    def __init__(self):
        self.files = {}
        self.draft = True
        self.race = False

    def api(self, repo, endpoint, **kwargs):
        return {'draft': self.draft, 'assets': [{'name': n, 'size': len(b)} for n, b in self.files.items()]}

    def gh(self, *args):
        if args[:2] == ('release', 'upload'):
            file = Path(args[3])
            if file.name in self.files:
                raise GitHubError('HTTP 422 already exists')
            self.files[file.name] = file.read_bytes()
            if self.race:
                self.race = False
                raise GitHubError('HTTP 422 concurrent upload won')
        elif args[:2] == ('release', 'download'):
            name = args[args.index('--pattern') + 1]
            directory = Path(args[args.index('--dir') + 1])
            (directory / name).write_bytes(self.files[name])
        elif args[:2] == ('release', 'edit'):
            self.draft = False
        else:
            raise AssertionError(args)
        return ''


class PlatformTests(unittest.TestCase):
    def test_invalid_editor_assets_preserve_existing_architecture_checksums(self):
        for group in platform.PLATFORMS:
            for invalid in ('missing', 'empty', 'symlink', 'unexpected'):
                with self.subTest(platform=group, invalid=invalid), tempfile.TemporaryDirectory() as temporary:
                    directory = Path(temporary)
                    target = platform.targets('editor', {}, group)[0]
                    asset = directory / asset_name('v1.0.0', target)
                    asset.write_bytes(b'archive')
                    platform.prepare('editor', {}, 'v1.0.0', directory, group)
                    checksum = directory / f'SHA256SUMS-{group}'
                    original = checksum.read_bytes()
                    if invalid == 'missing':
                        asset.unlink()
                    elif invalid == 'empty':
                        asset.write_bytes(b'')
                    elif invalid == 'symlink':
                        asset.unlink()
                        asset.symlink_to(checksum)
                    else:
                        (directory / 'unexpected').write_bytes(b'extra')
                    with self.assertRaises(ValueError):
                        platform.prepare('editor', {}, 'v1.0.0', directory, group)
                    self.assertEqual(checksum.read_bytes(), original)

    def test_editor_publishes_one_architecture_then_adds_another_without_clobber(self):
        remote = Remote()
        with tempfile.TemporaryDirectory() as temporary, patch.dict('os.environ', GH_REPO=REPO), \
             patch.object(platform, 'api', side_effect=remote.api), patch.object(platform, 'gh', side_effect=remote.gh), \
             patch.object(platform, 'reserve'), patch.object(publisher, 'source'), \
             patch.object(publisher, 'definition', return_value=({'version': '1.0.0'}, 'v1.0.0')), \
             patch.object(publisher, 'validate_versions'), patch.object(publisher, 'repair_latest') as latest:
            root = Path(temporary)
            for os_name, legacy in (('linux', 'SHA256SUMS'), ('macos', 'SHA256SUMS-macos')):
                checksum_lines = []
                for arch in ('amd64', 'arm64'):
                    group = f'{os_name}-{arch}'
                    directory = root / group
                    directory.mkdir()
                    name = f'focus-editor-v1.0.0-{group}.tar.gz'
                    asset = directory / name
                    asset.write_bytes(group.encode())
                    checksum_lines.append(f'{digest(asset)}  {name}')
                    platform.publish('editor', SHA, directory, group, publisher)
                    self.assertFalse(remote.draft)
                    self.assertIn(name, remote.files)
                    self.assertIn(f'SHA256SUMS-{group}', remote.files)
                    if arch == 'amd64':
                        self.assertNotIn(legacy, remote.files)
                    snapshot = remote.files.copy()
                    platform.publish('editor', SHA, directory, group, publisher)
                    self.assertEqual(remote.files, snapshot)
                self.assertEqual(remote.files[legacy].decode().splitlines(), checksum_lines)
            self.assertEqual(latest.call_count, 8)

    def test_workspace_addon_requires_native_and_musl_only_for_its_architecture(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            addon_files(directory, 'linux-amd64')
            files = platform.prepare('fixture', MANIFEST, 'addon_fixture_1.0.0', directory, 'linux-amd64')
            self.assertEqual(len(files), 5)
            (directory / index_name('x86_64-unknown-linux-musl')).unlink()
            with self.assertRaises(FileNotFoundError):
                platform.prepare('fixture', MANIFEST, 'addon_fixture_1.0.0', directory, 'linux-amd64')

    def test_addon_becomes_public_before_other_architectures_and_finishes_legacy_catalog(self):
        remote = Remote()
        with tempfile.TemporaryDirectory() as temporary, patch.dict('os.environ', GH_REPO=REPO), \
             patch.object(platform, 'api', side_effect=remote.api), patch.object(platform, 'gh', side_effect=remote.gh), \
             patch.object(platform, 'reserve'), patch.object(publisher, 'source'), \
             patch.object(publisher, 'definition', return_value=(MANIFEST, 'addon_fixture_1.0.0')), \
             patch.object(publisher.publish_addon, 'definition', return_value=(None, MANIFEST)):
            for group in platform.PLATFORMS:
                directory = Path(temporary) / group
                directory.mkdir()
                addon_files(directory, group)
                platform.publish('fixture', SHA, directory, group, publisher)
                self.assertFalse(remote.draft)
                if group == 'linux-amd64':
                    self.assertNotIn('addons.json', remote.files)
            self.assertEqual(len(json.loads(remote.files['addons.json'])['packages']), 6)
            self.assertIn('SHA256SUMS', remote.files)

    def test_tampered_architecture_cannot_reserve_a_tag(self):
        with tempfile.TemporaryDirectory() as temporary, patch.dict('os.environ', GH_REPO=REPO), \
             patch.object(publisher, 'source'), patch.object(publisher, 'definition', return_value=(MANIFEST, 'addon_fixture_1.0.0')), \
             patch.object(platform, 'reserve') as reserve:
            directory = Path(temporary)
            data = addon_files(directory, 'linux-amd64')
            (directory / data['packages'][0]['archive']).write_bytes(b'tampered')
            with self.assertRaisesRegex(ValueError, 'checksum mismatch'):
                platform.publish('fixture', SHA, directory, 'linux-amd64', publisher)
            reserve.assert_not_called()

    def test_parallel_upload_race_verifies_bytes_and_rejects_replacement(self):
        remote = Remote()
        remote.race = True
        with tempfile.TemporaryDirectory() as temporary, patch.object(platform, 'api', side_effect=remote.api), \
             patch.object(platform, 'gh', side_effect=remote.gh):
            file = Path(temporary) / 'archive'
            file.write_bytes(b'original')
            platform.upload(REPO, 'tag', file)
            platform.upload(REPO, 'tag', file)
            file.write_bytes(b'modified')
            with self.assertRaisesRegex(ValueError, 'differs'):
                platform.upload(REPO, 'tag', file)
            self.assertEqual(remote.files['archive'], b'original')

    def test_release_creation_race_revalidates_the_winning_release(self):
        with patch.object(publisher.publish_addon, 'tag_sha', return_value=SHA), \
             patch.object(publisher, 'reserve_editor', side_effect=[GitHubError('HTTP 422'), False]) as reserve, \
             patch.object(platform, 'api', return_value={'draft': True}):
            platform.reserve('editor', SHA, REPO, 'v1.0.0', publisher)
            self.assertEqual(reserve.call_count, 2)
        with patch.object(publisher.publish_addon, 'tag_sha', return_value='b'*40), \
             patch.object(publisher, 'reserve_editor') as reserve:
            with self.assertRaisesRegex(ValueError, 'another tested source'):
                platform.reserve('editor', SHA, REPO, 'v1.0.0', publisher)
            reserve.assert_not_called()


class IncrementalIndexTests(unittest.TestCase):
    def test_registration_adds_targets_without_replacing_existing_packages(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            first = root / 'first'; first.mkdir()
            second = root / 'second'; second.mkdir()
            one = addon_files(first, 'linux-amd64')
            two = addon_files(second, 'macos-arm64')
            planned = index()
            partial = registry.register(planned, 'fixture', one['release'], one)
            self.assertEqual(len(registry.record(partial, 'fixture', '1.0.0')['packages']), 2)
            registry.validate_transition(planned, partial)
            complete = registry.register(partial, 'fixture', two['release'], two)
            registry.validate_transition(partial, complete)
            self.assertEqual(len(registry.record(complete, 'fixture', '1.0.0')['packages']), 3)
            self.assertEqual(registry.register(complete, 'fixture', one['release'], one), complete)
            for change in ('remove', 'replace', 'metadata', 'target'):
                changed = copy.deepcopy(complete)
                item = registry.record(changed, 'fixture', '1.0.0')
                if change == 'remove': item['packages'].pop()
                elif change == 'replace': item['packages'][0]['sha256'] = 'b'*64
                elif change == 'metadata': item['expected_targets'].pop()
                else: item['packages'][0]['target'] = 'unexpected'
                with self.subTest(change=change), self.assertRaises(ValueError):
                    registry.validate_transition(complete, changed)

    def test_concurrent_index_writes_preserve_another_architecture(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            one_dir = root / 'one'; one_dir.mkdir()
            two_dir = root / 'two'; two_dir.mkdir()
            one = addon_files(one_dir, 'linux-amd64')
            two = addon_files(two_dir, 'macos-arm64')
            latest = registry.register(index(), 'fixture', one['release'], one)
            with patch.object(registry, 'api', return_value={'draft': False, 'prerelease': False}), \
                 patch.object(registry, 'remote', side_effect=[(index(), 'old'), (latest, 'new')]), \
                 patch.object(registry, 'gh', side_effect=[GitHubError('HTTP 409'), '']) as gh, \
                 patch.object(registry.time, 'sleep'):
                registry.update_remote(REPO, 'fixture', two['release'], two)
                body = json.loads(gh.call_args.kwargs['input_data'])
                merged = json.loads(base64.b64decode(body['content']))
                self.assertEqual(body['sha'], 'new')
                self.assertEqual(len(registry.record(merged, 'fixture', '1.0.0')['packages']), 3)

    def test_existing_plan_can_gain_expected_targets_but_published_history_cannot(self):
        original = index()
        del original['addons'][0]['versions'][0]['expected_targets']
        registry.validate_transition(original, index())
        with patch.object(registry, 'remote', return_value=(original, 'old')), patch.object(registry, 'gh') as gh:
            registry.ensure_remote_plan(REPO, MANIFEST, incremental=True)
            body = json.loads(gh.call_args.kwargs['input_data'])
            updated = json.loads(base64.b64decode(body['content']))
            self.assertEqual(updated, index())
        with tempfile.TemporaryDirectory() as temporary:
            data = addon_files(Path(temporary), 'linux-amd64')
            historical = registry.register(index(), 'fixture', data['release'], data)
            del historical['addons'][0]['versions'][0]['expected_targets']
            with patch.object(registry, 'remote', return_value=(historical, 'old')), \
                 patch.object(registry, 'gh') as gh:
                with self.assertRaisesRegex(ValueError, 'Historical published'):
                    registry.ensure_remote_plan(REPO, MANIFEST, incremental=True)
                gh.assert_not_called()

    def test_registration_survives_more_than_five_competing_architecture_writes(self):
        with tempfile.TemporaryDirectory() as temporary:
            data = addon_files(Path(temporary), 'linux-amd64')
            with patch.object(registry, 'api', return_value={'draft': False, 'prerelease': False}), \
                 patch.object(registry, 'remote', return_value=(index(), 'blob')), \
                 patch.object(registry, 'gh', side_effect=[GitHubError('HTTP 409')] * 6 + ['']) as gh, \
                 patch.object(registry.time, 'sleep'):
                registry.update_remote(REPO, 'fixture', data['release'], data)
                self.assertEqual(gh.call_count, 7)
