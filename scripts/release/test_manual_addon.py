"""Manual addon releases use an immutable tested commit and complete catalog."""
import base64
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import addon_index
from addon_release import index_name, release_targets
from github_api import GitHubError
import manual_addon as manual
from test_platform_release import MANIFEST, REPO, SHA, Remote, addon_files, index

ADDON = MANIFEST['id']
TAG = f'addon_{ADDON}_{MANIFEST["version"]}'
RUN_ID = '42'


class ManualAddonTests(unittest.TestCase):
    def test_version_history_covers_index_tags_and_drafts_for_selected_addon(self):
        with (patch.object(addon_index, 'remote', return_value=(index(), 'blob')),
              patch.object(manual.manual_source, 'git', return_value=f'{TAG}\naddon_fixture_1.2.0'),
              patch.object(manual, 'release_pages', return_value=[[
                  {'tag_name': 'addon_fixture_1.3.0', 'draft': True},
                  {'tag_name': 'addon_fixture_2.0.0-rc.1'},
                  {'tag_name': 'addon_another_3.0.0'},
                  {'tag_name': 'v4.0.0'},
              ]])):
            self.assertEqual(manual.version_history(REPO, ADDON), {'1.0.0', '1.2.0', '1.3.0'})

    def test_prepare_updates_only_the_selected_addon_metadata(self):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            manifest = root / 'addon.toml'
            manifest.write_text('id = "fixture"\nversion = "1.0.0"\neditor_version_req = ">=1.0.0, <2.0.0"\n')
            project = '[package]\nname = "fixture"\nversion = "1.0.0"\n'
            (root / 'Cargo.toml').write_text(project)
            (root / 'Cargo.lock').write_text(project.replace('[package]', '[[package]]'))
            with (patch.object(manual.publish_addon, 'definition', return_value=(manifest, MANIFEST)),
                  patch.object(manual, 'version_history', return_value={'1.2.0'}),
                  patch.object(manual.manual_source, 'create_bundle') as create):
                manual.prepare(REPO, SHA, ADDON, 'patch', '', '', '3.0.0')
            self.assertEqual(create.call_args.args[:2], (SHA, manual.BUNDLE))
            changes = create.call_args.args[2]
            self.assertEqual(set(changes), {str(root / name) for name in ('addon.toml', 'Cargo.toml', 'Cargo.lock')})
            self.assertTrue(all('version = "1.2.1"' in contents for contents in changes.values()))
            self.assertIn('>=1.0.0, <3.0.0', changes[str(manifest)])
            self.assertIn('version = "1.0.0"', manifest.read_text())

    def test_checks_complete_package_set_before_tagging_then_retries_draft(self):
        remote = Remote()
        releases = []
        tag_sha = None
        failed = True

        def create_release(repo, endpoint, data):
            self.assertEqual(endpoint, 'releases')
            self.assertEqual(data['target_commitish'], SHA)
            self.assertTrue(data['draft'])
            release = dict(data, id=1, prerelease=False)
            releases.append(release)
            return release

        def push_tag(sha, tag):
            nonlocal tag_sha
            self.assertEqual(tag, TAG)
            tag_sha = sha

        def gh(*args):
            if args[:2] == ('release', 'upload') and failed and remote.files:
                raise GitHubError('HTTP 503 unavailable')
            result = remote.gh(*args)
            releases[0]['draft'] = remote.draft
            return result

        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            artifacts = root / 'artifacts'
            artifacts.mkdir()
            for group in manual.platform.PLATFORMS:
                folder = root / group
                folder.mkdir()
                catalog = addon_files(folder, group)
                for package in catalog['packages']:
                    target = package['target']
                    artifact = artifacts / f'release-{ADDON}-{target}'
                    artifact.mkdir()
                    for name in (package['archive'], index_name(target)):
                        (folder / name).rename(artifact / name)
            with (patch.object(manual.manual_source, 'git', return_value=SHA),
                  patch.object(manual.manual_source, 'push_tag', side_effect=push_tag) as push,
                  patch.object(manual.publish_addon, 'tag_sha', side_effect=lambda *args: tag_sha),
                  patch.object(manual.publish_addon, 'check', return_value=(MANIFEST, {'release': TAG})),
                  patch.object(manual.publish_addon, 'definition', return_value=(None, MANIFEST)),
                  patch.object(manual, 'release_pages', return_value=[releases]),
                  patch.object(manual, 'api', side_effect=create_release),
                  patch.object(manual, 'gh', side_effect=gh),
                  patch.multiple(manual.platform, api=remote.api, gh=gh)):
                archive = next(artifacts.glob('*/*.tar.gz'))
                original = archive.read_bytes()
                archive.write_bytes(b'tampered')
                with self.assertRaisesRegex(ValueError, 'checksum mismatch'):
                    manual.publish(REPO, ADDON, SHA, RUN_ID, artifacts)
                push.assert_not_called()
                archive.write_bytes(original)

                tag_sha = 'b' * 40
                with self.assertRaisesRegex(ValueError, 'tagged for other inputs'):
                    manual.publish(REPO, ADDON, SHA, RUN_ID, artifacts)
                tag_sha = None
                with self.assertRaises(GitHubError):
                    manual.publish(REPO, ADDON, SHA, RUN_ID, artifacts)
                self.assertTrue(remote.draft)
                self.assertEqual(len(remote.files), 1)
                failed = False
                manual.publish(REPO, ADDON, SHA, RUN_ID, artifacts)
                self.assertFalse(remote.draft)
                catalog = json.loads(remote.files['addons.json'])
                self.assertEqual({p['target'] for p in catalog['packages']}, set(release_targets(MANIFEST)))
                self.assertIn('SHA256SUMS-linux-arm64', remote.files)
                files = remote.files.copy()
                manual.publish(REPO, ADDON, SHA, RUN_ID, artifacts)
                self.assertEqual(remote.files, files)
                push.assert_called_once_with(SHA, TAG)

    def test_detached_index_plan_registers_only_all_targets(self):
        initial = {'schema': 1, 'addons': [{'id': ADDON, 'path': f'addons/{ADDON}', 'versions': []}]}
        with (patch.object(addon_index, 'remote', return_value=(initial, 'blob')) as remote,
              patch.object(addon_index, 'gh') as gh):
            addon_index.ensure_remote_plan(REPO, MANIFEST, incremental=True, detached_source=SHA)
            planned = json.loads(base64.b64decode(json.loads(gh.call_args.kwargs['input_data'])['content']))
            addon_index.validate_transition(initial, planned)
            self.assertEqual(addon_index.record(planned, ADDON, MANIFEST['version'])['detached_source'], SHA)
            remote.return_value = (planned, 'blob')
            gh.reset_mock()
            addon_index.ensure_remote_plan(REPO, MANIFEST, incremental=True, detached_source=SHA)
            gh.assert_not_called()
            with self.assertRaisesRegex(ValueError, 'another release source'):
                addon_index.ensure_remote_plan(REPO, MANIFEST, incremental=True)
        with TemporaryDirectory() as temporary:
            directory = Path(temporary)
            catalogs = [addon_files(directory, group) for group in manual.platform.PLATFORMS]
            with self.assertRaisesRegex(ValueError, 'all configured packages'):
                addon_index.register(planned, ADDON, TAG, catalogs[0])
            combined = dict(catalogs[0], packages=[p for catalog in catalogs for p in catalog['packages']])
            published = addon_index.register(planned, ADDON, TAG, combined)
            addon_index.validate_transition(planned, published)
            self.assertEqual(addon_index.register(published, ADDON, TAG, combined), published)

    def test_indexing_requires_the_published_tag_and_original_run(self):
        release = {'body': manual.marker(SHA, RUN_ID), 'draft': False, 'prerelease': False,
                   'html_url': f'https://github.com/{REPO}/releases/tag/{TAG}'}
        with (patch.object(manual, 'api', return_value=release),
              patch.object(manual.manual_source, 'git', return_value=SHA),
              patch.object(manual.publish_addon, 'check', return_value=(MANIFEST, {'release': TAG})),
              patch.object(manual.publish_addon, 'tag_sha', return_value=SHA),
              patch.object(addon_index, 'ensure_remote_plan') as plan,
              patch.object(addon_index, 'update_remote') as register):
            with self.assertRaisesRegex(ValueError, 'tested commit and run'):
                manual.index_release(REPO, ADDON, SHA, '99')
            plan.assert_not_called()
            register.assert_not_called()
            manual.index_release(REPO, ADDON, SHA, RUN_ID)
            plan.assert_called_once_with(REPO, MANIFEST, incremental=True, detached_source=SHA)
            register.assert_called_once_with(REPO, ADDON, TAG)


if __name__ == '__main__':
    unittest.main()
