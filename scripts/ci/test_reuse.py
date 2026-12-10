from io import BytesIO
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import reuse


class ReuseTests(unittest.TestCase):
    def setUp(self):
        self.repo = 'owner/repo'
        self.base, self.head, self.after, self.tree = (letter * 40 for letter in 'abcd')
        self.image = 'ghcr.io/owner/repo-ci@sha256:' + 'e' * 64
        self.event = dict(ref='refs/heads/main', before=self.base, after=self.after,
                          created=False, deleted=False, forced=False)
        repository = {'full_name': self.repo}
        self.pull = dict(number=54, merged_at='now', merge_commit_sha=self.after,
                         base=dict(ref='main', repo=repository), head=dict(sha=self.head, repo=repository))
        self.run = dict(id=42, run_attempt=2, path='.github/workflows/test.yml', event='pull_request',
                        status='completed', conclusion='success', head_sha=self.head, head_repository=repository)
        self.artifact = dict(id=55, name='pr-test-record-2', expired=False, size_in_bytes=512)
        self.record = dict(pr=54, base=self.base, head=self.head, tree=self.tree, image=self.image, attempt=2)

        for name, result in (
            ('git', None), ('pages', [[self.pull]]), ('ancestor', True),
            ('api', None), ('download_record', self.record),
        ):
            setattr(self, name, self.enterContext(patch.object(reuse, name, return_value=result)))
        self.git.side_effect = lambda *args: self.base if args[0] == 'show' else self.tree
        self.api.side_effect = self.api_response
        self.current_run = self.run.copy()

    def api_response(self, repo, endpoint):
        if endpoint.startswith('actions/workflows/test.yml/runs?') and f'head_sha={self.head}' in endpoint:
            return {'workflow_runs': [self.run]}
        if endpoint == 'actions/runs/42/artifacts?name=pr-test-record-2':
            return {'total_count': 1, 'artifacts': [self.artifact]}
        if endpoint == 'actions/runs/42':
            return self.current_run
        raise AssertionError(endpoint)

    def lookup(self, has_releases=False):
        return reuse.find_reusable_run(self.repo, self.event, self.image, has_releases)

    def test_current_base_squash_and_merge(self):
        for parents in (self.base, f'{self.base} {self.head}'):
            with self.subTest(parents=parents):
                self.git.side_effect = lambda *args: parents if args[0] == 'show' else self.tree
                self.assertEqual(self.lookup(), (42, 2))
                self.ancestor.assert_called_with(self.repo, self.base, self.head)

    def test_release_and_unavailable_image_do_not_query_api(self):
        self.assertIsNone(self.lookup(has_releases=True))
        self.image = ''
        self.assertIsNone(self.lookup())
        self.pages.assert_not_called()
        self.api.assert_not_called()

    def test_direct_and_ambiguous_pushes(self):
        for candidates in ([], [dict(self.pull, merge_commit_sha=self.head)], [self.pull, dict(self.pull, number=55)]):
            with self.subTest(candidates=candidates):
                self.pages.return_value = [candidates]
                self.assertIsNone(self.lookup())
        self.api.assert_not_called()

    def test_multiple_first_parent_commits_and_unexpected_merge_parent(self):
        for parents in (self.head, f'{self.base} {self.tree}'):
            with self.subTest(parents=parents):
                self.git.side_effect = None
                self.git.return_value = parents
                self.assertIsNone(self.lookup())
        self.api.assert_not_called()

    def test_fork_and_diverged_head(self):
        with patch.dict(self.pull['head'], repo={'full_name': 'fork/repo'}):
            self.assertIsNone(self.lookup())
        self.ancestor.return_value = False
        self.assertIsNone(self.lookup())
        self.api.assert_not_called()

    def test_stale_base_or_mismatched_evidence(self):
        for field, value in (('base', self.head), ('head', self.after), ('tree', self.head),
                             ('image', 'different'), ('pr', 55), ('attempt', 1)):
            with self.subTest(field=field), patch.dict(self.record, {field: value}):
                self.assertIsNone(self.lookup())

    def test_ineligible_runs_never_read_artifacts(self):
        for field, value in (('event', 'push'), ('status', 'in_progress'), ('conclusion', 'failure'),
                             ('path', '.github/workflows/other.yml'), ('head_sha', self.after),
                             ('head_repository', {'full_name': 'fork/repo'})):
            with self.subTest(field=field), patch.dict(self.run, {field: value}):
                self.assertIsNone(self.lookup())
        self.download_record.assert_not_called()

    def test_missing_expired_and_previous_attempt_artifacts(self):
        for artifact in (None, dict(self.artifact, expired=True), dict(self.artifact, name='pr-test-record-1')):
            with self.subTest(artifact=artifact):
                self.artifact = artifact
                if artifact is None:
                    with patch.object(reuse, 'api', side_effect=[
                        {'workflow_runs': [self.run]}, {'total_count': 0, 'artifacts': []},
                    ]):
                        self.assertIsNone(self.lookup())
                else:
                    self.assertIsNone(self.lookup())
        self.download_record.assert_not_called()

    def test_rerun_race_invalidates_downloaded_record(self):
        self.current_run.update(run_attempt=3, status='in_progress', conclusion=None)
        self.assertIsNone(self.lookup())
        self.download_record.assert_called_once_with(self.repo, 55)

    def test_api_failure_leaves_reuse_output_unset(self):
        self.api.side_effect = reuse.GitHubError('HTTP 503')
        with tempfile.TemporaryDirectory() as folder:
            event_file = Path(folder) / 'event.json'
            event_file.write_text(json.dumps(self.event))
            output = Path(folder) / 'output'
            env = dict(GITHUB_EVENT_PATH=str(event_file), GITHUB_REPOSITORY=self.repo,
                       GITHUB_OUTPUT=str(output), CI_IMAGE=self.image, HAS_RELEASES='false')
            with patch.dict(os.environ, env):
                reuse.main()
            self.assertFalse(output.exists())


class RecordDownloadTests(unittest.TestCase):
    def test_reads_only_the_small_named_json_entry(self):
        for name, content, expected in (
            ('pr-test-record.json', '{"attempt": 1}', {'attempt': 1}),
            ('../pr-test-record.json', '{"attempt": 1}', None),
            ('pr-test-record.json', ' ' * 4097, None),
        ):
            with self.subTest(name=name, length=len(content)):
                archive = BytesIO()
                with zipfile.ZipFile(archive, 'w') as bundle:
                    bundle.writestr(name, content)
                with patch.object(reuse.subprocess, 'check_output', return_value=archive.getvalue()):
                    self.assertEqual(reuse.download_record('owner/repo', 42), expected)
