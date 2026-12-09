"""Verify release removal ordering and retry behavior without remote writes."""
import base64
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import subprocess
import unittest
from unittest.mock import patch

import remove_release


class RemoveReleaseTests(unittest.TestCase):
    def setUp(self):
        self.addon_tag = 'addon_sample_1.2.3'
        self.retired_tag = 'addon_retired_tool_1.2.3'
        self.tag_only = 'addon_tag_only_1.2.3'
        self.editor_tag = 'v1.2.3'
        selected = {'version': '1.2.3', 'release': self.addon_tag, 'status': 'reserved', 'packages': []}
        other = dict(selected, version='1.2.4', release='addon_sample_1.2.4')
        self.index = {'schema': 1, 'addons': [
            {'id': 'sample', 'path': 'addons/sample', 'versions': [selected, other]},
            {'id': 'other', 'path': 'addons/other', 'versions': []},
        ]}
        self.releases = {1: self.addon_tag, 2: self.editor_tag, 3: self.retired_tag, 4: other['release']}
        self.tags = set(self.releases.values()) | {self.tag_only}
        self.writes = []
        self.errors = {}
        self.stdout = StringIO()
        self.stderr = StringIO()
        mocks = (
            patch('github_api.subprocess.run', side_effect=self.request),
            patch.object(remove_release, 'manifests', return_value=[(None, {'id': 'source-only'})]),
            redirect_stdout(self.stdout),
            redirect_stderr(self.stderr),
        )
        for mock in mocks:
            self.enterContext(mock)

    def request(self, args, *, input, **kwargs):
        self.assertEqual(args[:2], ['gh', 'api'])
        endpoint = next(arg.removeprefix('repos/owner/repo/') for arg in args
                        if arg.startswith('repos/owner/repo/'))
        if '--method' in args:
            self.writes.append(endpoint)
        if endpoint in self.errors:
            return subprocess.CompletedProcess(args, 1, '', f'GitHub error (HTTP {self.errors[endpoint]})')
        if endpoint == 'releases?per_page=100':
            return subprocess.CompletedProcess(args, 0, ' '.join(
                json.dumps([{'id': key, 'tag_name': tag, 'draft': key == 3}])
                for key, tag in self.releases.items()) or '[]', '')
        if endpoint.startswith('git/matching-refs/tags/'):
            prefix = endpoint.removeprefix('git/matching-refs/tags/')
            result = [{'ref': f'refs/tags/{tag}'} for tag in self.tags if tag.startswith(prefix)]
        elif endpoint == 'contents/addons.json?ref=main':
            result = {'sha': 'catalog-blob', 'content': base64.b64encode(json.dumps(self.index).encode()).decode()}
        elif endpoint == 'contents/addons.json':
            body = json.loads(input)
            self.assertEqual((body['branch'], body['sha']), ('main', 'catalog-blob'))
            self.index = json.loads(base64.b64decode(body['content']))
            result = {}
        elif endpoint.startswith('releases/'):
            del self.releases[int(endpoint.removeprefix('releases/'))]
            result = {}
        elif endpoint.startswith('git/refs/tags/'):
            self.tags.remove(endpoint.removeprefix('git/refs/tags/'))
            result = {}
        elif endpoint.startswith('git/ref/tags/'):
            tag = endpoint.removeprefix('git/ref/tags/')
            if tag not in self.tags:
                return subprocess.CompletedProcess(args, 1, '', 'Reference not found (HTTP 404)')
            result = {'ref': f'refs/tags/{tag}'}
        else:
            self.fail(f'Unexpected endpoint {endpoint}')
        return subprocess.CompletedProcess(args, 0, json.dumps(result), '')

    def run_cli(self, *args):
        return remove_release.main(['--repo', 'owner/repo', *args])

    def test_preview_selects_exact_deduplicated_versions_without_writing(self):
        self.assertEqual(self.run_cli('1.2.3', '--addon', 'sample', 'v1.2.3',
                                      '--addon', 'sample', '1.2.4', '--editor'), 0)
        output = self.stdout.getvalue()
        self.assertEqual(output.count(f'{self.addon_tag}:'), 1)
        self.assertIn('addon_sample_1.2.4: remove catalog version', output)
        self.assertIn(f'{self.editor_tag}: delete GitHub release, delete tag', output)
        self.assertNotIn(self.retired_tag, output)
        self.assertEqual(self.writes, [])

    def test_apply_removes_catalog_first_and_includes_drafts_and_orphan_tags(self):
        self.assertEqual(self.run_cli('1.2.3', '--all-addons', '--editor', '--apply'), 0)
        self.assertEqual(self.writes, [
            'contents/addons.json',
            'releases/3', f'git/refs/tags/{self.retired_tag}',
            'releases/1', f'git/refs/tags/{self.addon_tag}',
            f'git/refs/tags/{self.tag_only}',
            'releases/2', f'git/refs/tags/{self.editor_tag}',
        ])
        self.assertEqual(self.index['addons'][1], {'id': 'other', 'path': 'addons/other', 'versions': []})
        self.assertEqual([v['version'] for v in self.index['addons'][0]['versions']], ['1.2.4'])
        self.writes.clear()
        self.assertEqual(self.run_cli('1.2.3', '--all-addons', '--editor', '--apply'), 0)
        self.assertEqual(self.writes, [])

    def test_failed_release_keeps_its_tag_and_failed_tag_can_be_retried(self):
        args = ('1.2.3', '--all-addons', '--apply')
        self.errors = {'releases/1': 403, f'git/refs/tags/{self.retired_tag}': 422}
        self.assertEqual(self.run_cli(*args), 1)
        self.assertIn(f'{self.addon_tag}: release deletion failed', self.stderr.getvalue())
        self.assertIn(f'{self.retired_tag}: tag deletion failed', self.stderr.getvalue())
        self.assertNotIn(f'git/refs/tags/{self.addon_tag}', self.writes)
        self.assertNotIn(self.tag_only, self.tags)
        self.errors.clear()
        self.writes.clear()
        self.assertEqual(self.run_cli(*args), 0)
        self.assertEqual(self.writes, [f'git/refs/tags/{self.retired_tag}',
                                      'releases/1', f'git/refs/tags/{self.addon_tag}'])

    def test_catalog_conflict_blocks_every_deletion(self):
        self.errors['contents/addons.json'] = 409
        self.assertEqual(self.run_cli('1.2.3', '--editor', '--addon', 'sample', '--apply'), 1)
        self.assertIn('Catalog update failed', self.stderr.getvalue())
        self.assertEqual(self.writes, ['contents/addons.json'])

    def test_explicit_retired_addon_with_a_draft_and_no_tag(self):
        self.tags.remove(self.retired_tag)
        self.assertEqual(self.run_cli('1.2.3', '--addon', 'retired_tool', '--apply'), 0)
        self.assertEqual(self.writes, ['releases/3'])

    def test_absence_after_delete_error_is_confirmed(self):
        endpoint = f'git/refs/tags/{self.editor_tag}'

        def concurrent_deletion(args, **kwargs):
            if f'repos/owner/repo/{endpoint}' in args:
                self.tags.remove(self.editor_tag)
                self.errors[endpoint] = 422
            return self.request(args, **kwargs)

        with patch('github_api.subprocess.run', side_effect=concurrent_deletion):
            self.assertEqual(self.run_cli('1.2.3', '--editor', '--apply'), 0)
        self.assertEqual(self.writes, ['releases/2', endpoint])

    def test_invalid_args_prevent_mutations(self):
        for args in (('1.2.3', '--apply'), ('1.2.3', '--addon', 'sam', '--apply'),
                     ('1.2.3', '--editor', '--app')):
            with self.subTest(args=args), self.assertRaises(SystemExit) as error:
                self.run_cli(*args)
            self.assertEqual(error.exception.code, 2)
        self.assertEqual(self.run_cli('1.02.3', '--editor', '--apply'), 1)
        self.assertEqual(self.writes, [])


if __name__ == '__main__':
    unittest.main()
