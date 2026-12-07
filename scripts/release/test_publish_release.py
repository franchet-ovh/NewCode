import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import publish_release as release
from addon_release import NATIVE_ADDON_TARGETS
from package import asset_name

SHA='a'*40


class PublicationTests(unittest.TestCase):
    def test_editor_reserves_a_draft_at_tested_sha(self):
        with patch.object(release,'api',return_value=None), \
             patch.object(release.publish_addon,'tag_sha',return_value=None), \
             patch.object(release,'gh') as gh:
            self.assertFalse(release.reserve_editor('owner/repo','v1.0.0',SHA))
            self.assertIn('--draft',gh.call_args.args)
            self.assertIn(SHA,gh.call_args.args)

    def test_editor_retries_original_source_and_rejects_moved_tags(self):
        for draft in [True,False]:
            with patch.object(release,'api',return_value={'draft':draft,'body':f'Editor source: {SHA}'}), \
                 patch.object(release.publish_addon,'tag_sha',return_value=SHA),patch.object(release,'gh') as gh:
                self.assertEqual(release.reserve_editor('owner/repo','v1.0.0',SHA),not draft)
                gh.assert_not_called()
        with patch.object(release,'api',return_value={'draft':True,'body':'old'}), \
             patch.object(release.publish_addon,'tag_sha',return_value='b'*40),patch.object(release,'gh') as gh:
            with self.assertRaises(ValueError):release.reserve_editor('owner/repo','v1.0.0',SHA)
            gh.assert_not_called()

    def test_incomplete_editor_assets_cannot_reserve_or_publish(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(release,'source'), \
             patch.dict('os.environ',GH_REPO='owner/repo'), \
             patch.object(release,'definition',return_value=({'version':'1.0.0'},'v1.0.0')), \
             patch.object(release,'validate_versions'),patch.object(release,'reserve_editor') as reserve:
            with self.assertRaises(RuntimeError):release.publish('editor',SHA,Path(directory))
            reserve.assert_not_called()

    def test_complete_editor_assets_publish_then_repair_latest_semver(self):
        with tempfile.TemporaryDirectory() as directory,patch.dict('os.environ',GH_REPO='owner/repo'), \
             patch.object(release,'source'),patch.object(release,'definition',return_value=({'version':'1.0.0'},'v1.0.0')), \
             patch.object(release,'validate_versions'),patch.object(release,'reserve_editor',return_value=False), \
             patch.object(release.publish_addon,'release_pages',return_value=[[{'tag_name':'v1.0.0','draft':False,'prerelease':False},{'tag_name':'v2.0.0','draft':False,'prerelease':False},{'tag_name':'addon_first_9.0.0','draft':False,'prerelease':False}]]), \
             patch.object(release,'gh') as gh:
            for target in NATIVE_ADDON_TARGETS:(Path(directory)/asset_name('v1.0.0',target)).write_bytes(b'archive')
            release.publish('editor',SHA,Path(directory))
            self.assertEqual(gh.call_args.args,('release','edit','v2.0.0','--repo','owner/repo','--latest=true'))
            upload=gh.call_args_list[0].args
            self.assertEqual(upload[:3],('release','upload','v1.0.0'))
            self.assertTrue((Path(directory)/'SHA256SUMS').exists())
            self.assertTrue((Path(directory)/'SHA256SUMS-macos').exists())

    def test_addon_failure_cannot_create_a_release(self):
        with patch.object(release,'source'),patch.object(release,'definition',return_value=({},'addon_first_1.0.0')), \
             patch.object(release.publish_addon,'finalize',side_effect=ValueError('bad checksum')), \
             patch.object(release.publish_addon,'reserve') as reserve,patch.object(release,'gh') as gh,patch.dict('os.environ',GH_REPO='owner/repo'):
            with self.assertRaises(ValueError):release.publish('first',SHA,Path('dist'))
            reserve.assert_not_called();gh.assert_not_called()

    def test_completed_addon_retries_preserve_assets_and_source_sha(self):
        with patch.object(release, 'source'), \
             patch.object(release, 'definition', return_value=({}, 'addon_first_1.0.0')), \
             patch.object(release.publish_addon, 'finalize'), \
             patch.object(release.publish_addon, 'reserve', return_value=('addon_first_1.0.0', True, SHA)), \
             patch.object(release, 'gh') as gh, patch.dict('os.environ', GH_REPO='owner/repo'):
            release.publish('first', SHA, Path('dist'))
            gh.assert_not_called()
        with patch.object(release, 'source'), \
             patch.object(release, 'definition', return_value=({}, 'addon_first_1.0.0')), \
             patch.object(release.publish_addon, 'finalize'), \
             patch.object(release.publish_addon, 'reserve', return_value=('addon_first_1.0.0', False, 'b'*40)), \
             patch.object(release, 'gh') as gh, patch.dict('os.environ', GH_REPO='owner/repo'):
            with self.assertRaisesRegex(ValueError, 'tested SHA'):
                release.publish('first', SHA, Path('dist'))
            gh.assert_not_called()

    def test_source_must_equal_checkout_and_be_on_main(self):
        with patch.object(release.subprocess,'check_output',return_value='b'*40):
            with self.assertRaises(ValueError):release.source(SHA)
        with patch.object(release.subprocess,'check_output',return_value=SHA),patch.object(release.subprocess,'run') as command:
            release.source(SHA)
            self.assertEqual(command.call_args.args[0][-2:],[SHA,'origin/main'])

    def test_latest_rechecks_when_a_newer_editor_publishes_concurrently(self):
        older = {'tag_name': 'v1.0.0', 'draft': False, 'prerelease': False}
        newer = dict(older, tag_name='v2.0.0')
        with patch.object(release.publish_addon, 'release_pages', side_effect=[[[older]], [[older, newer]], [[older, newer]]]), \
             patch.object(release, 'gh') as gh:
            release.repair_latest('owner/repo')
            self.assertEqual([call.args[2] for call in gh.call_args_list], ['v1.0.0', 'v2.0.0'])
