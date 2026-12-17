"""Do not mistake authentication or transport errors for an unused release tag."""
import json
import subprocess
import unittest
from unittest.mock import patch

import github_api


class GitHubApiTests(unittest.TestCase):
    def test_paginated_json_arrays_and_objects(self):
        with patch.object(github_api, 'gh', return_value='[1,2]\n[3]'):
            self.assertEqual(github_api.pages('owner/repo', 'pulls'), [[1, 2], [3]])
        with patch.object(github_api, 'gh', return_value='{"workflow_runs":[]}\n{"workflow_runs":[1]}'):
            self.assertEqual(github_api.pages('owner/repo', 'runs'),
                             [{'workflow_runs': []}, {'workflow_runs': [1]}])

    def test_only_404_means_missing(self):
        for status in (403, 404, 429, 500):
            with patch.object(github_api, 'gh', side_effect=github_api.GitHubError(f'GitHub failed (HTTP {status})')):
                if status == 404:
                    self.assertIsNone(github_api.api('owner/repo', 'releases/tags/addon_fixture_1.0.0', missing=True))
                else:
                    with self.assertRaises(github_api.GitHubError):
                        github_api.api('owner/repo', 'releases/tags/addon_fixture_1.0.0', missing=True)

    def test_json_bodies_preserve_literal_text_without_shell_interpolation(self):
        body = {'content': 'newlines\nquotes " and $(literal) `literal`'}
        with patch.object(github_api.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, '{"sha":"commit"}', '')) as run:
            self.assertEqual(github_api.api('owner/repo', 'git/commits', body), {'sha': 'commit'})
            args, kwargs = run.call_args
            self.assertEqual(args[0][-2:], ['--input', '-'])
            self.assertEqual(json.loads(kwargs['input']), body)
            self.assertNotIn('shell', kwargs)

    def test_release_pagination_supports_older_gh_json_streams(self):
        pages = [[{'tag_name': 'addon_first_0.4.9', 'body': 'brackets [] and newlines\n'}],
                 [{'tag_name': 'addon_first_0.4.10', 'draft': True}], []]
        for output in ['\n'.join(json.dumps(page, indent=2) for page in pages),
                       ''.join(json.dumps(page) for page in pages)]:
            with patch.object(github_api, 'gh', return_value=' \n' + output + '\n ') as gh:
                self.assertEqual(github_api.release_pages('owner/repo'), pages)
                gh.assert_called_once_with('api', '--paginate', 'repos/owner/repo/releases?per_page=100')
        with patch.object(github_api, 'gh', return_value='[]'):
            self.assertEqual(github_api.release_pages('owner/repo'), [[]])

    def test_invalid_or_incomplete_release_pages_fail_instead_of_ignoring_versions(self):
        for output in ['', ' \n ', '{"message":"error"}', '[]\n[{', '[]\ntruncated']:
            with patch.object(github_api, 'gh', return_value=output):
                with self.assertRaises(ValueError):
                    github_api.release_pages('owner/repo')


if __name__ == '__main__':
    unittest.main()
