"""Verify workflow dispatch selection and parameters without a network connection."""
from contextlib import redirect_stderr, redirect_stdout
import io
import unittest
from unittest.mock import patch

import release_addon as cli

SHA = 'a' * 40


class ReleaseAddonTests(unittest.TestCase):
    def invoke(self, args, answers=(), interactive=False, fail=None):
        addons = ('github', 'codex', 'lsp-rust', 'removed')
        index = {'addons': [{'id': addon, 'path': f'addons/{addon}', 'versions': [{'version': '1.0.0'}]}
                            for addon in addons]}
        calls = []

        def api(repo, endpoint, data=None):
            if endpoint == f'git/trees/{SHA}?recursive=1':
                return {'tree': [{'type': 'blob', 'path': f'addons/{addon}/addon.toml'}
                                 for addon in addons if addon != 'removed']}
            self.assertEqual(endpoint, cli.WORKFLOW)
            calls.append((repo, data))
            if data['inputs']['addon'] == fail:
                raise RuntimeError('simulated dispatch failure')
            return {'html_url': f'https://github.com/{repo}/actions/runs/{len(calls)}'}

        def contents(repo, sha, path):
            addon = path.split('/')[1]
            return f'id = "{addon}"\nversion = "1.0.0"\neditor_version_req = ">=0.5.0, <0.6.0"\n'

        out, err = io.StringIO(), io.StringIO()
        with (patch.object(cli.shutil, 'which', return_value='/bin/gh'),
              patch.object(cli, 'gh'), patch.object(cli, 'discover', return_value=(SHA, index)),
              patch.object(cli, 'contents', side_effect=contents), patch.object(cli, 'api', side_effect=api),
              patch.object(cli.sys.stdin, 'isatty', return_value=interactive),
              patch('builtins.input', side_effect=answers), redirect_stdout(out), redirect_stderr(err)):
            result = cli.main(args)
        return result, out.getvalue(), err.getvalue(), calls

    def test_one_call_per_addon_on_main_in_selection_order(self):
        code, out, err, calls = self.invoke(['--repo', 'owner/repo', '--addon', 'github', '--addon',
                                             'codex', '--addon', 'github', '--minor'])
        self.assertEqual((code, err), (0, ''))
        self.assertEqual(calls, [('owner/repo', {'ref': 'main', 'return_run_details': True,
                                                 'inputs': {'addon': addon, 'bump': 'minor'}})
                                 for addon in ('github', 'codex')])
        self.assertIn('github: https://github.com/owner/repo/actions/runs/1', out)
        self.assertIn('codex: https://github.com/owner/repo/actions/runs/2', out)

    def test_all_sends_optional_inputs_and_ignores_removed_source(self):
        code, _, err, calls = self.invoke(['--all', '--version', '2.1.0', '--from', '0.5.1', '--to', '0.7.0'])
        self.assertEqual((code, err), (0, ''))
        self.assertEqual([body['inputs'] for _, body in calls], [
            {'addon': addon, 'version': '2.1.0', 'editor_from': '0.5.1', 'editor_to': '0.7.0'}
            for addon in ('codex', 'github', 'lsp-rust')])

    def test_interactive_choices_and_cancellation(self):
        for answers, inputs in [
            (['1', ''], {'addon': 'codex', 'bump': 'patch'}),
            (['1', '3'], {'addon': 'codex', 'bump': 'major'}),
            (['1', '4', '0.1.0', '1.3.0'], {'addon': 'codex', 'version': '1.3.0'}),
        ]:
            code, _, err, calls = self.invoke([], answers, interactive=True)
            self.assertEqual((code, err), (0, ''))
            self.assertEqual([body['inputs'] for _, body in calls], [inputs])
        for answers in [['0'], [EOFError()], [KeyboardInterrupt()]]:
            code, _, _, calls = self.invoke(['--all'], answers, interactive=True)
            self.assertEqual(code, 130)
            self.assertEqual(calls, [])

    def test_invalid_selection_or_version_does_not_dispatch(self):
        for args in [
            ['--addon', 'github', '--addon', 'unknown', '--patch'],
            ['--all', '--version', '1.0.0'],
            ['--all', '--patch', '--from', '2.0.0'],
        ]:
            with self.subTest(args=args):
                code, _, _, calls = self.invoke(args)
                self.assertEqual(code, 1)
                self.assertEqual(calls, [])

    def test_dispatch_failure_reports_prior_run_and_addons_not_dispatched(self):
        code, out, err, calls = self.invoke(['--all', '--patch'], fail='github')
        self.assertEqual(code, 1)
        self.assertIn('/actions/runs/1', out)
        self.assertIn('Could not confirm dispatch for github', err)
        self.assertIn('Addons still awaiting dispatch: lsp-rust', err)
        self.assertEqual([body['inputs']['addon'] for _, body in calls], ['codex', 'github'])

    def test_noninteractive_requires_selection_and_release_argument(self):
        for args in [[], ['--all'], ['--minor'], ['--all', '--addon', 'github', '--patch']]:
            with (patch.object(cli.sys.stdin, 'isatty', return_value=False), patch.object(cli, 'gh') as gh,
                  redirect_stderr(io.StringIO()), self.assertRaises(SystemExit)):
                cli.main(args)
                gh.assert_not_called()


if __name__ == '__main__':
    unittest.main()
