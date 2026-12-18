"""Manual release source identity, target gating, and publication retries."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from addon_release import build_matrix
from github_api import GitHubError
import manual_editor as manual
import manual_source
from package import asset_name
import platform_release as platform
from test_platform_release import Remote

SHA = 'a' * 40
TAG = 'v3.0.0'
MARKER = f'Editor source: {SHA}\nManual release run: 42'


class ManualTests(unittest.TestCase):
    def test_explicit_version_must_exceed_source_and_existing_releases(self):
        changes = {'Cargo.toml': 'new project', 'Cargo.lock': 'new lock'}
        with (patch.object(manual, 'definition', return_value=({'version': '2.0.0'}, 'v2.0.0')),
              patch.object(manual, 'versions', return_value={'1.9.9', '2.1.0'}),
              patch.object(manual, 'Path'),
              patch.object(manual, 'editor_version_files', return_value=changes) as files,
              patch.object(manual_source, 'create_bundle') as create):
            for existing in ('1.9.9', '2.0.0', '2.1.0'):
                with self.assertRaises(ValueError):
                    manual.prepare('owner/repo', SHA, 'patch', existing)
            create.assert_not_called()
            manual.prepare('owner/repo', SHA, 'patch', '2.5.0')
            self.assertEqual(files.call_args.args[-1], '2.5.0')
            create.assert_called_once_with(SHA, manual.BUNDLE, changes, 'Release editor v2.5.0')

    def test_selects_bumps_above_stable_tags_and_drafts(self):
        for bump, expected in [('patch', '2.7.5'), ('minor', '2.8.0'), ('major', '3.0.0')]:
            with self.subTest(bump=bump), patch.object(manual, 'git', return_value=(
                    'refs/tags/v2.7.3\nrefs/tags/addon_sample_32.0.0\nrefs/tags/v8.0.0-rc.1')):
                with patch.object(manual, 'release_pages', return_value=[
                    [{'tag_name': '2.7.4', 'draft': True}, {'tag_name': 'v1.5.0', 'draft': False}]
                ]):
                    self.assertEqual(manual.bump_version('1.0.0', manual.versions('owner/repo'), bump), expected)
                    self.assertEqual(manual.bump_version('5.1.0', manual.versions('owner/repo'), 'patch'), '5.1.1')

    def test_bundle_restores_pinned_child_in_shallow_checkout(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source, shallow = root / 'source', root / 'shallow'
            source.mkdir()
            manifest = '[package]\nname = "focus-editor"\nversion = "1.0.0"\n'
            (source / 'Cargo.toml').write_text(manifest)
            (source / 'Cargo.lock').write_text('[[package]]\n' + manifest.split('\n', 1)[1])

            def run_git(*args):
                # Detached maintenance can still write pack files during fixture cleanup.
                return subprocess.check_output(
                    ['git', '-c', 'maintenance.auto=false', *args], cwd=source, text=True
                ).strip()

            run_git('init', '-q')
            run_git('add', '.')
            run_git('-c', 'user.name=Test', '-c', 'user.email=test@example.com', 'commit', '-qm', 'Fixture')
            base = run_git('rev-parse', 'HEAD')
            run_git('clone', '-q', '--depth=1', source.as_uri(), str(shallow))
            bundle = root / 'artifact' / 'editor.bundle'
            with (patch.object(manual_source, 'git', side_effect=run_git),
                  patch.object(manual, 'BUNDLE', bundle),
                  patch.object(manual, 'definition', return_value=({'version': '1.0.0'}, 'v1.0.0')),
                  patch.object(manual, 'versions', return_value={'1.0.0'}),
                  patch.object(manual, 'Path', side_effect=lambda name: source / name),
                  patch.object(manual_source, 'Path', side_effect=lambda name: source / name)):
                manual.prepare('owner/repo', base, 'patch')
                self.assertEqual(run_git('rev-parse', 'HEAD'), base)
                sha = run_git('bundle', 'list-heads', str(bundle)).split()[0]
                self.assertIn('version = "1.0.1"', run_git('show', f'{sha}:Cargo.toml'))
                self.assertIn('version = "1.0.1"', run_git('show', f'{sha}:Cargo.lock'))
                with self.assertRaisesRegex(ValueError, 'prepared source'):
                    manual.restore(base, SHA)
                source = shallow
                self.assertEqual(manual.restore(base, sha), sha)

    def test_publication_requires_all_four_and_retries_partial_upload(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            remote = Remote()
            targets = [row['target'] for row in build_matrix({})['include']]
            release = {'id': 42, 'tag_name': TAG, 'body': MARKER, 'prerelease': False, 'draft': True}
            tags = {}
            fail_upload = False

            def git(*args):
                if args[0] == 'rev-parse':
                    return SHA
                self.assertEqual(args[-1], f'{SHA}:refs/tags/{TAG}')
                tags[TAG] = SHA

            def gh(*args):
                if args[:2] == ('release', 'upload') and fail_upload and remote.files:
                    raise GitHubError('HTTP 503 unavailable')
                remote.gh(*args)
                release['draft'] = remote.draft

            with patch.multiple(manual, git=git, api=lambda *args: release, gh=gh), (
                patch.object(manual_source, 'git', git)
            ), (
                patch.object(manual, 'definition', return_value=({}, TAG))
            ), patch.object(manual, 'release_pages', return_value=[[]]) as releases, (
                patch.object(manual, 'tag_sha', side_effect=lambda repo, tag: tags.get(tag))
            ), patch.object(manual, 'repair_latest') as latest, (
                patch.multiple(platform, api=remote.api, gh=gh)
            ):
                def publish():
                    manual.publish('owner/repo', SHA, '42', root)

                for index, target in enumerate(targets):
                    folder = root / f'release-editor-{target}'
                    folder.mkdir()
                    (folder / asset_name(TAG, target)).write_bytes(target.encode())
                    if index < 3:
                        with self.assertRaisesRegex(ValueError, 'all four'):
                            publish()
                        self.assertEqual(tags, {})
                tags[TAG] = 'b' * 40
                with self.assertRaisesRegex(ValueError, 'tagged for other inputs'):
                    publish()
                tags.clear()

                fail_upload = True
                with self.assertRaises(GitHubError):
                    publish()
                self.assertTrue(remote.draft)
                self.assertEqual(len(remote.files), 1)
                latest.assert_not_called()
                releases.return_value[0].append(release)
                fail_upload = False

                name, original = next(iter(remote.files.items()))
                remote.files[name] = b'x' * len(original)
                with self.assertRaisesRegex(ValueError, 'Published asset differs'):
                    publish()
                self.assertEqual(len(remote.files), 1)
                remote.files[name] = original

                publish()
                self.assertFalse(remote.draft)
                self.assertEqual(len(remote.files), 10)
                for os_name, checksum in [('linux', 'SHA256SUMS'), ('macos', 'SHA256SUMS-macos')]:
                    lines = [contents for name, contents in remote.files.items()
                             if name.startswith(f'SHA256SUMS-{os_name}-')]
                    self.assertEqual(remote.files[checksum],
                                     b''.join(sorted(lines, key=lambda line: line.split(b'  ', 1)[1])))
                original_assets = dict(remote.files)
                publish()
                self.assertEqual(remote.files, original_assets)
                self.assertEqual(latest.call_count, 2)
