"""Version preparation creates reviewed PRs, never public releases or local edits."""
import io
import unittest
from contextlib import redirect_stdout, redirect_stderr
from unittest.mock import patch
import release_editor as cli

SHA = 'a' * 40
PROJECT = '[package]\nname="focus-editor"\nversion="0.7.4"\n[dependencies]\nserde="1"\n'
LOCK = 'version=4\n[[package]]\nname="focus-editor"\nversion="0.7.4"\n[[package]]\nname="serde"\nversion="1.0.0"\nsource="registry"\n'


class ReleaseEditorTests(unittest.TestCase):
    def invoke(self, args=(), current='0.7.4', versions=None):
        with patch.object(cli.shutil, 'which', return_value='/bin/gh'), \
             patch.object(cli, 'source_version', return_value=(SHA,current)), \
             patch.object(cli, 'release_versions', return_value=versions or ['0.8.0']), \
             patch.object(cli, 'gh') as gh, \
             patch.object(cli, 'contents', side_effect=lambda repo,sha,path: {'Cargo.toml':PROJECT,'Cargo.lock':LOCK}[path]), \
             patch.object(cli, 'create_pr') as pr, redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            result = cli.main(list(args))
        self.assertFalse(any(call.args[:2] == ('release','create') for call in gh.call_args_list))
        return result, pr

    def test_default_prepares_next_patch_in_one_pr(self):
        code, pr = self.invoke()
        self.assertEqual(code,0)
        repo,sha,changes,releases=pr.call_args.args
        self.assertEqual(sha,SHA)
        self.assertEqual(releases,[('editor','0.8.1')])
        self.assertEqual(set(changes),{'Cargo.toml','Cargo.lock'})
        self.assertIn('version = "0.8.1"', changes['Cargo.toml'])
        self.assertIn('version="1.0.0"', changes['Cargo.lock'])

    def test_explicit_and_bumped_versions(self):
        for args,version in [(['--version','1.2.3'],'1.2.3'),(['--minor'],'0.9.0'),(['--major'],'1.0.0')]:
            code, pr=self.invoke(args)
            self.assertEqual(code,0)
            self.assertEqual(pr.call_args.args[3],[('editor',version)])

    def test_reserved_equal_or_older_version_cannot_create_a_pr(self):
        for version in ['0.7.3','0.7.4','0.8.0']:
            code,pr=self.invoke(['--version',version])
            self.assertEqual(code,1)
            pr.assert_not_called()

    def test_with_addons_prepares_one_atomic_batch_pr(self):
        index={'schema':1,'addons':[{'id':'fixture','path':'addons/fixture','versions':[]}]}
        with patch.object(cli, 'remote', return_value=(index,'blob')), \
             patch.object(cli, 'api',return_value={'tree':[{'type':'blob','path':'addons/fixture/addon.toml'}]}), \
             patch.object(cli, 'prepare_addon_changes',return_value=({'addons/fixture/addon.toml':'new'},[('fixture','1.1.0')])) as addons:
            code,pr=self.invoke(['--with-addon'])
        self.assertEqual(code,0)
        pr.assert_called_once()
        self.assertEqual(pr.call_args.args[3],[('editor','0.8.1'),('fixture','1.1.0')])
        self.assertIn('addons/fixture/addon.toml',pr.call_args.args[2])
        self.assertEqual(addons.call_args.args[2:], (index, ['fixture']))

    def test_source_discovery_is_pinned_and_validates_editor_identity(self):
        with patch.object(cli,'gh',side_effect=[SHA,PROJECT]) as gh:
            self.assertEqual(cli.source_version('owner/repo'),(SHA,'0.7.4'))
            self.assertIn(SHA,gh.call_args.args[1])
        with patch.object(cli,'gh',side_effect=['bad',PROJECT]):
            with self.assertRaises(ValueError):cli.source_version('owner/repo')

    def test_release_discovery_ignores_addon_and_prerelease_tags(self):
        with patch.object(cli,'release_pages',return_value=[[{'tag_name':'v1.0.0'}, {'tag_name':'addon_first_99.0.0'}, {'tag_name':'v2.0.0-rc.1'}, {'tag_name':'v1.1.0','draft':True}]]):
            self.assertEqual(cli.release_versions('owner/repo'),['1.0.0','1.1.0'])
