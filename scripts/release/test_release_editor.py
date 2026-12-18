"""Verify editor and optional addon dispatches without a network connection."""
from contextlib import redirect_stderr, redirect_stdout
import io
import unittest
from unittest.mock import patch

import release_editor as cli


class ReleaseEditorTests(unittest.TestCase):
    def invoke(self, args=(), failure=None):
        out, err = io.StringIO(), io.StringIO()
        with (patch.object(cli.shutil, 'which', return_value='/bin/gh'),
              patch.object(cli, 'api', return_value={'html_url': 'https://github.com/owner/repo/actions/runs/42'},
                           side_effect=failure) as dispatch,
              patch.object(cli.release_addon, 'run') as addons,
              redirect_stdout(out), redirect_stderr(err)):
            result = cli.main(list(args))
        return result, out.getvalue(), err.getvalue(), dispatch, addons

    def test_dispatches_each_version_option_on_main(self):
        for args, inputs in [
            ([], {'bump': 'patch'}),
            (['--patch'], {'bump': 'patch'}),
            (['--minor'], {'bump': 'minor'}),
            (['--major'], {'bump': 'major'}),
            (['--version', '2.1.0'], {'version': '2.1.0'}),
        ]:
            with self.subTest(args=args):
                code, out, err, dispatch, addons = self.invoke(args)
                self.assertEqual((code, err), (0, ''))
                dispatch.assert_called_once_with(cli.release_addon.DEFAULT_REPO, cli.WORKFLOW,
                                                 {'ref': 'main', 'inputs': inputs, 'return_run_details': True})
                self.assertIn('https://github.com/owner/repo/actions/runs/42', out)
                addons.assert_not_called()

    def test_with_addon_dispatches_minor_releases_in_the_same_repository(self):
        code, _, err, dispatch, addons = self.invoke(['--repo', 'owner/repo', '--major', '--with-addon'])
        self.assertEqual((code, err), (0, ''))
        dispatch.assert_called_once_with('owner/repo', cli.WORKFLOW,
                                         {'ref': 'main', 'inputs': {'bump': 'major'}, 'return_run_details': True})
        addons.assert_called_once_with(['--repo', 'owner/repo', '--all', '--minor'])

    def test_invalid_version_does_not_dispatch(self):
        code, _, err, dispatch, addons = self.invoke(['--version', '1.0.0-rc.1'])
        self.assertEqual(code, 1)
        self.assertIn('Error:', err)
        dispatch.assert_not_called()
        addons.assert_not_called()

    def test_failed_editor_dispatch_skips_addons(self):
        code, _, err, dispatch, addons = self.invoke(['--with-addon'], failure=RuntimeError('dispatch failed'))
        self.assertEqual(code, 1)
        self.assertIn('dispatch failed', err)
        dispatch.assert_called_once()
        addons.assert_not_called()
