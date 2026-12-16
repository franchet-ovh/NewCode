from contextlib import redirect_stderr
from io import StringIO
import unittest
from unittest.mock import patch
import publish_release as release

SHA='a'*40


class PublicationTests(unittest.TestCase):
    def test_missing_platform_or_target_fails_before_accessing_release_state(self):
        for command in ('plan', 'publish', 'index', 'package'):
            argv = [command, '--component', 'editor']
            if command != 'package':
                argv.extend(['--source-sha', SHA])
            with self.subTest(command=command), patch.object(release, 'definition') as definition, \
                 patch.object(release, 'source') as source, redirect_stderr(StringIO()):
                with self.assertRaises(SystemExit) as error:
                    release.main(argv)
                self.assertEqual(error.exception.code, 2)
                definition.assert_not_called()
                source.assert_not_called()

    def test_package_uses_shared_addon_packager(self):
        target = 'x86_64-unknown-linux-musl'
        tag = 'addon_fixture_1.0.0'
        with patch.object(release, 'definition', return_value=({}, tag)), \
             patch.object(release.publish_addon, 'package') as package:
            release.main(['package', '--component', 'fixture', '--target', target])
            package.assert_called_once_with('fixture', tag, target)

    def test_publish_uses_architecture_publisher(self):
        import platform_release
        with patch.object(release, 'definition', return_value=({}, 'v1.0.0')), \
             patch.object(platform_release, 'publish') as publish:
            release.main(['publish', '--component', 'editor', '--source-sha', SHA,
                          '--platform', 'macos-arm64'])
            self.assertEqual(publish.call_args.args[:4],
                             ('editor', SHA, release.ROOT / 'dist', 'macos-arm64'))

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

    def test_source_must_equal_checkout_and_be_on_main(self):
        with patch.object(release.subprocess,'check_output',return_value='b'*40):
            with self.assertRaises(ValueError):release.source(SHA)
        with patch.object(release.subprocess,'check_output',return_value=SHA),patch.object(release.subprocess,'run') as command:
            release.source(SHA)
            self.assertEqual(command.call_args.args[0][-2:],[SHA,'origin/main'])

    def test_latest_rechecks_when_a_newer_editor_publishes_concurrently(self):
        older = {'tag_name': 'v1.0.0', 'draft': False, 'prerelease': False}
        newer = dict(older, tag_name='v2.0.0')
        with patch.object(release, 'release_pages', side_effect=[[[older]], [[older, newer]], [[older, newer]]]), \
             patch.object(release, 'gh') as gh:
            release.repair_latest('owner/repo')
            self.assertEqual([call.args[2] for call in gh.call_args_list], ['v1.0.0', 'v2.0.0'])

    def test_latest_selects_highest_public_stable_editor_version(self):
        releases = [dict(tag_name=tag, draft=draft, prerelease=prerelease)
                    for tag, draft, prerelease in (
                        ('v1.9.0', False, False), ('v1.10.0', False, False),
                        ('addon_first_99.0.0', False, False), ('v3.0.0', True, False),
                        ('v2.0.0-rc.1', False, True))]
        with patch.object(release, 'release_pages', return_value=[releases]), \
             patch.object(release, 'gh') as gh:
            release.repair_latest('owner/repo')
            gh.assert_called_once_with('release', 'edit', 'v1.10.0', '--repo',
                                       'owner/repo', '--latest=true')
