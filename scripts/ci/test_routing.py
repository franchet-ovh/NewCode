import json
import unittest
from unittest.mock import patch
import routing
from github_api import GitHubError


def event():
    return {'ref': 'refs/heads/feature', 'after': 'new', 'before': 'old',
            'pull_request': {'base': {'sha': 'base'}, 'head': {'ref': 'feature', 'sha': 'new', 'repo': {'full_name': 'owner/repo'}}}}


class RoutingTests(unittest.TestCase):
    def test_pushes_with_a_pr_route_only_to_the_pr(self):
        with patch.object(routing, 'pages', return_value=[[{'head': event()['pull_request']['head']}]]):
            self.assertFalse(routing.route('push', event(), 'owner/repo')['run'])
            self.assertTrue(routing.route('pull_request', event(), 'owner/repo')['run'])
        with patch.object(routing, 'pages', return_value=[[]]):
            result = routing.route('push', event(), 'owner/repo')
            self.assertTrue(result['run'])
            self.assertEqual(result['base'], 'origin/main')

    def test_same_branch_name_in_a_fork_does_not_suppress_push_tests(self):
        head = dict(event()['pull_request']['head'], repo={'full_name': 'fork/repo'})
        with patch.object(routing, 'pages', return_value=[[{'head': head}]]):
            self.assertTrue(routing.route('push', event(), 'owner/repo')['run'])

    def test_main_never_queries_open_prs_and_branch_deletion_does_not_test(self):
        main = dict(event(), ref='refs/heads/main')
        with patch.object(routing, 'pages') as pages:
            self.assertTrue(routing.route('push', main, 'owner/repo')['main'])
            self.assertFalse(routing.route('push', dict(event(), deleted=True), 'owner/repo')['run'])
            pages.assert_not_called()

    def test_paginated_json_arrays_and_objects(self):
        with patch.object(routing, 'gh', return_value='[1,2]\n[3]'):
            self.assertEqual(routing.pages('owner/repo', 'pulls'), [[1,2],[3]])
        with patch.object(routing, 'gh', return_value='{"workflow_runs":[]}\n{"workflow_runs":[1]}'):
            self.assertEqual(len(routing.pages('owner/repo', 'runs')), 2)

    def test_pr_cancels_only_its_included_push_runs_not_pr_or_newer_work(self):
        runs = [{'id': i, 'event': kind, 'head_branch': branch, 'head_sha': sha, 'status': status}
                for i, kind, branch, sha, status in [
                    (1,'push','feature','old','in_progress'),
                    (2,'push','feature','newer','in_progress'),
                    (3,'push','other','old','queued'),
                    (4,'pull_request','feature','old','in_progress'),
                    (5,'push','feature','old','completed'),
                    (6,'push','main','old','in_progress')]]
        with patch.object(routing, 'pages', return_value=[{'workflow_runs': runs}]), \
             patch.object(routing, 'ancestor', side_effect=lambda repo, old, new: old=='old'), \
             patch.object(routing, 'gh') as gh:
            self.assertEqual(routing.cancel_superseded('owner/repo','pull_request',event(),99), [1])
            gh.assert_called_once()

    def test_main_cancels_squashed_integrated_work_and_keeps_unrelated_runs(self):
        runs = [{'id': i,'event':'pull_request','head_branch':name,'head_sha':sha,'status':'queued'}
                for i,name,sha in [(1,'merged','squash-source'),(2,'other','unrelated'),(3,'merged','newer')]]
        with patch.object(routing, 'integrated_heads', return_value={'new-main','squash-source'}), \
             patch.object(routing, 'pages', return_value=[{'workflow_runs': runs}]), \
             patch.object(routing, 'ancestor', side_effect=lambda repo, old, new: old==new), \
             patch.object(routing, 'gh'):
            self.assertEqual(routing.cancel_superseded('owner/repo','push',dict(event(),ref='refs/heads/main'),99), [1])

    def test_fork_pr_never_uses_cancellation_permission(self):
        value = event(); value['pull_request']['head']['repo']['full_name']='fork/repo'
        with patch.object(routing, 'gh') as gh:
            self.assertEqual(routing.cancel_superseded('owner/repo','pull_request',value,99), [])
            gh.assert_not_called()

    def test_integrated_heads_uses_only_new_commits_and_merged_main_prs(self):
        pulls = [{'merged_at':'now','base':{'ref':'main'},'head':{'sha':'squashed'}},
                 {'merged_at':None,'base':{'ref':'main'},'head':{'sha':'open'}}]
        with patch.object(routing.subprocess, 'check_output', return_value='merge\n'), \
             patch.object(routing, 'pages', return_value=[pulls]):
            self.assertEqual(routing.integrated_heads('owner/repo',event()), {'new','squashed'})

    def test_initial_main_push_does_not_scan_repository_history(self):
        with patch.object(routing.subprocess, 'check_output') as git, patch.object(routing, 'pages') as pages:
            self.assertEqual(routing.integrated_heads('owner/repo', dict(event(), before='0'*40)), {'new'})
            git.assert_not_called()
            pages.assert_not_called()

    def test_completed_run_races_are_ignored_but_permission_errors_fail(self):
        run = {'id': 1, 'event': 'push', 'head_branch': 'feature', 'head_sha': 'new', 'status': 'queued'}
        for status in (404, 409, 403):
            with self.subTest(status=status), \
                 patch.object(routing, 'pages', return_value=[{'workflow_runs': [run]}]), \
                 patch.object(routing, 'gh', side_effect=GitHubError(f'HTTP {status}')):
                if status == 403:
                    with self.assertRaises(GitHubError):
                        routing.cancel_superseded('owner/repo', 'pull_request', event(), 99)
                else:
                    self.assertEqual(routing.cancel_superseded('owner/repo', 'pull_request', event(), 99), [])

    def test_compare_does_not_cancel_unrelated_or_unavailable_commits(self):
        for status, expected in [('ahead',True),('identical',True),('behind',False),('diverged',False)]:
            with patch.object(routing, 'api', return_value={'status':status}):
                self.assertEqual(routing.ancestor('owner/repo','old','new'),expected)
        with patch.object(routing,'api',return_value=None):
            self.assertFalse(routing.ancestor('owner/repo','old','new'))
