"""Durable release selection, publication history, import, and concurrent registration."""
import base64
import copy
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import addon_index as registry
from addon_release import RELEASE_TARGETS, MACOS_TARGETS, CONTAINER_TARGETS
from github_api import GitHubError
from import_addon_index import import_history


def fixture():
    return {'schema': 1, 'addons': [{'id': 'fixture', 'path': 'addons/fixture', 'versions': [{
        'version': '1.0.0', 'release': 'addon_fixture_1.0.0', 'status': 'planned',
        'protocol': 1, 'editor_version_req': '>=0.5.0, <0.6.0', 'packages': []}]}]}


def catalog():
    return {'schema': 2, 'release': 'addon_fixture_1.0.0', 'packages': [{
        'id': 'fixture', 'name': 'Fixture', 'version': '1.0.0', 'protocol': 1,
        'editor_version_req': '>=0.5.0, <0.6.0', 'target': target,
        'archive': f'fixture-{target}.tar.gz', 'size': 10, 'sha256': 'a'*64,
    } for target in RELEASE_TARGETS]}


class IndexTests(unittest.TestCase):
    def source(self, root):
        path = root/'addons/fixture'
        path.mkdir(parents=True)
        (path/'addon.toml').write_text('category="Test"\nid="fixture"\nname="Fixture"\nversion="1.0.0"\nprotocol=1\neditor_version_req=">=0.5.0, <0.6.0"\nexecutable="program"\nicon="icon.png"\n')
        (path/'Cargo.toml').write_text('[package]\nname="fixture"\nversion="1.0.0"\n')
        (path/'Cargo.lock').write_text('version=4\n[[package]]\nname="fixture"\nversion="1.0.0"\n')

    def test_durable_plans_select_retries_and_index_only_commits_select_nothing(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.source(root)
            index = fixture()
            self.assertEqual(registry.validate_source(root, index), ['fixture'])
            # Unrelated code changes cannot lose release intent.
            (root/'addons/fixture/code.rs').write_text('changed')
            self.assertEqual(registry.validate_source(root, index), ['fixture'])
            published = registry.register(index, 'fixture', 'addon_fixture_1.0.0', catalog())
            self.assertEqual(registry.validate_source(root, published), [])
            index['addons'][0]['versions'][0]['version'] = '1.0.1'
            index['addons'][0]['versions'][0]['release'] = 'addon_fixture_1.0.1'
            with self.assertRaisesRegex(ValueError, 'differs from committed manifest'):
                registry.validate_source(root, index)

    def test_registration_preserves_other_versions_and_is_idempotent(self):
        index = fixture()
        previous = copy.deepcopy(index)
        published = registry.register(index, 'fixture', 'addon_fixture_1.0.0', catalog())
        self.assertEqual(index, previous)
        # Exercise the actual write/read boundary: encoding sorts package targets.
        saved = json.loads(registry.encode(published))
        self.assertEqual(saved, registry.register(saved, 'fixture', 'addon_fixture_1.0.0', catalog()))
        next_version = dict(index['addons'][0]['versions'][0], version='1.1.0', release='addon_fixture_1.1.0')
        index['addons'][0]['versions'].append(next_version)
        updated = registry.register(index, 'fixture', 'addon_fixture_1.0.0', catalog())
        self.assertEqual(registry.record(updated, 'fixture', '1.1.0'), next_version)
        changed = catalog()
        changed['packages'][0]['sha256'] = 'b'*64
        with self.assertRaisesRegex(ValueError, 'cannot be replaced'):
            registry.register(published, 'fixture', 'addon_fixture_1.0.0', changed)
        incomplete = catalog()
        incomplete['packages'].pop()
        with self.assertRaisesRegex(ValueError, 'All native release targets'):
            registry.register(index, 'fixture', 'addon_fixture_1.0.0', incomplete)

    def test_new_releases_require_macos_and_workspace_container_packages(self):
        for execution in ('host', 'workspace'):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                self.source(root)
                source = root / 'addons/fixture/addon.toml'
                source.write_text(f'execution="{execution}"\n' + source.read_text())
                complete = catalog()
                targets = RELEASE_TARGETS + MACOS_TARGETS
                if execution == 'workspace':
                    targets += CONTAINER_TARGETS
                template = complete['packages'][0]
                complete['packages'] = [dict(template, target=target, archive=f'fixture-{target}.tar.gz') for target in targets]
                with patch.object(registry, 'ROOT', root):
                    published = registry.register(fixture(), 'fixture', 'addon_fixture_1.0.0', complete)
                    self.assertEqual(len(registry.record(published, 'fixture', '1.0.0')['packages']), len(targets))
                    for target in targets:
                        incomplete = copy.deepcopy(complete)
                        incomplete['packages'] = [p for p in complete['packages'] if p['target'] != target]
                        with self.assertRaisesRegex(ValueError, 'All native release targets'):
                            registry.register(fixture(), 'fixture', 'addon_fixture_1.0.0', incomplete)

    def test_published_linux_history_is_unchanged_under_new_source_policy(self):
        published = registry.register(fixture(), 'fixture', 'addon_fixture_1.0.0', catalog())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.source(root)
            with patch.object(registry, 'ROOT', root):
                self.assertEqual(published, registry.register(published, 'fixture', 'addon_fixture_1.0.0', catalog()))
                changed = catalog()
                changed['packages'].append(dict(changed['packages'][0], target=MACOS_TARGETS[0]))
                with self.assertRaises(ValueError):
                    registry.register(published, 'fixture', 'addon_fixture_1.0.0', changed)

    def test_history_cannot_be_deleted_or_reused(self):
        before = registry.register(fixture(), 'fixture', 'addon_fixture_1.0.0', catalog())
        after = copy.deepcopy(before)
        after['addons'][0]['versions'].append(dict(fixture()['addons'][0]['versions'][0], version='1.0.1', release='addon_fixture_1.0.1'))
        registry.validate_transition(before, after)
        for change in ['remove', 'replace', 'older']:
            after = copy.deepcopy(before)
            if change == 'remove':
                after['addons'][0]['versions'] = []
            elif change == 'replace':
                after['addons'][0]['versions'][0]['packages'][0]['sha256'] = 'b'*64
            else:
                after['addons'][0]['versions'].append(dict(fixture()['addons'][0]['versions'][0], version='0.9.0', release='addon_fixture_0.9.0'))
            with self.assertRaises(ValueError):
                registry.validate_transition(before, after)

    def test_main_can_remove_versions_while_retaining_other_history_checks(self):
        before = registry.register(fixture(), 'fixture', 'addon_fixture_1.0.0', catalog())
        before['addons'][0]['versions'].append(dict(
            fixture()['addons'][0]['versions'][0], version='1.0.1', release='addon_fixture_1.0.1'))
        after = copy.deepcopy(before)
        after['addons'][0]['versions'].pop()
        registry.validate_transition(before, after, allow_removals=True)

        after['addons'][0]['versions'][0]['packages'][0]['sha256'] = 'b' * 64
        with self.assertRaises(ValueError):
            registry.validate_transition(before, after, allow_removals=True)
        after['addons'].clear()
        with self.assertRaises(ValueError):
            registry.validate_transition(before, after, allow_removals=True)

    def test_concurrent_publication_rereads_and_merges_latest_index(self):
        index = fixture()
        latest = copy.deepcopy(index)
        latest['addons'].append({'id': 'other', 'path': 'addons/other', 'versions': []})
        written = []
        def query(*args, input_data=None):
            if args[0] == 'release':
                return json.dumps(catalog())
            written.append(json.loads(input_data))
            if len(written) == 1:
                raise GitHubError('conflict (HTTP 409)')
            return '{}'
        with patch.object(registry, 'api', return_value={'draft': False, 'prerelease': False}), patch.object(registry, 'remote', side_effect=[(index, 'old-blob'), (latest, 'new-blob')]), patch.object(registry, 'gh', side_effect=query), patch.object(registry.time, 'sleep'):
            registry.update_remote('owner/repo', 'fixture', 'addon_fixture_1.0.0')
        self.assertEqual([body['sha'] for body in written], ['old-blob', 'new-blob'])
        import base64
        final = json.loads(base64.b64decode(written[-1]['content']))
        self.assertEqual(registry.entry(final, 'other'), latest['addons'][1])
        self.assertEqual(registry.record(final, 'fixture', '1.0.0')['status'], 'published')

    def test_api_failure_and_private_release_do_not_modify_index(self):
        for release in [{'draft': True, 'prerelease': False}, {'draft': False, 'prerelease': True}]:
            with patch.object(registry, 'api', return_value=release), patch.object(registry, 'gh') as query:
                with self.assertRaises(ValueError):
                    registry.update_remote('owner/repo', 'fixture', 'addon_fixture_1.0.0')
                query.assert_not_called()
        with patch.object(registry, 'api', side_effect=GitHubError('forbidden (HTTP 403)')), patch.object(registry, 'remote') as remote:
            with self.assertRaises(GitHubError):
                registry.update_remote('owner/repo', 'fixture', 'addon_fixture_1.0.0')
            remote.assert_not_called()

    def test_invalid_metadata_is_not_installable(self):
        published = registry.register(fixture(), 'fixture', 'addon_fixture_1.0.0', catalog())
        for field, value in [('id', 'other'), ('version', '9.0.0'), ('editor_version_req', '>=99.0.0'), ('archive', '../escape.tar.gz'), ('size', 0), ('sha256', 'bad'), ('source_release', 'wrong')]:
            index = copy.deepcopy(published)
            index['addons'][0]['versions'][0]['packages'][0][field] = value
            with self.assertRaises(ValueError):
                registry.validate(index)
        planned = fixture()
        planned['addons'][0]['versions'][0]['packages'] = catalog()['packages']
        with self.assertRaises(ValueError):
            registry.validate(planned)

    def test_import_reserves_drafts_and_broken_releases_without_advertising_them(self):
        releases = [{'tag_name': f'addon_fixture_{version}', 'draft': draft, 'prerelease': False, 'assets': [
            {'name': p['archive'], 'size': p['size']} for p in catalog()['packages']]} for version, draft in [('1.0.0', False), ('1.1.0', True), ('0.9.0', False)]]
        def query(*args):
            if args[0] == 'api':
                return json.dumps(releases)
            if args[2] == 'addon_fixture_0.9.0':
                raise RuntimeError('missing catalog')
            return json.dumps(catalog())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.source(root)
            index, warnings = import_history('owner/repo', root, query)
        self.assertEqual(registry.record(index, 'fixture', '1.0.0')['status'], 'published')
        self.assertEqual(registry.record(index, 'fixture', '1.1.0')['status'], 'reserved')
        self.assertEqual(registry.record(index, 'fixture', '0.9.0')['status'], 'reserved')
        self.assertEqual(len(warnings), 1)
        registry.validate(index)

    def test_large_remote_index_uses_raw_content_and_keeps_the_file_revision(self):
        with patch.object(registry, 'api', return_value={'encoding': 'none', 'sha': 'file-revision'}), patch.object(registry, 'gh', return_value=json.dumps(fixture())) as query:
            index, sha = registry.remote('owner/repo', 'commit')
        self.assertEqual((index, sha), (fixture(), 'file-revision'))
        query.assert_called_once_with('api', 'repos/owner/repo/git/blobs/file-revision',
                                      '-H', 'Accept: application/vnd.github.raw+json')

    def test_superseded_plans_remain_reserved_and_cannot_be_reused(self):
        before = fixture()
        after = copy.deepcopy(before)
        after['addons'][0]['versions'][0]['status'] = 'reserved'
        after['addons'][0]['versions'].append(dict(before['addons'][0]['versions'][0], version='1.0.1', release='addon_fixture_1.0.1'))
        registry.validate_transition(before, after)
        with self.assertRaisesRegex(ValueError, 'matching planned/published'):
            registry.register(after, 'fixture', 'addon_fixture_1.0.0', catalog())


class AutomaticPlanTests(unittest.TestCase):
    def test_manifest_bump_creates_a_plan_without_mutating_history(self):
        index = fixture()
        old = copy.deepcopy(index)
        definition = {'id':'fixture','version':'1.0.1','protocol':1,'editor_version_req':'>=0.5.0, <0.6.0'}
        result = registry.ensure_plan(index, definition)
        self.assertEqual(index, old)
        self.assertEqual(registry.record(result,'fixture','1.0.0')['status'],'reserved')
        self.assertEqual(registry.record(result,'fixture','1.0.1')['status'],'planned')
        registry.validate_transition(index,result)
        self.assertEqual(registry.ensure_plan(result,definition),result)

    def test_first_addon_can_be_planned_and_reserved_versions_never_reused(self):
        definition={'id':'new','version':'0.1.0','protocol':1,'editor_version_req':'>=0.5.0, <0.6.0'}
        result=registry.ensure_plan({'schema':1,'addons':[]},definition)
        self.assertEqual(registry.record(result,'new','0.1.0')['status'],'planned')
        registry.record(result,'new','0.1.0')['status']='reserved'
        with self.assertRaises(ValueError):registry.ensure_plan(result,definition)

    def test_concurrent_plan_writes_retry_without_losing_other_records(self):
        definition={'id':'fixture','version':'1.0.1','protocol':1,'editor_version_req':'>=0.5.0, <0.6.0'}
        concurrent=fixture()
        concurrent['addons'].append({'id':'other','path':'addons/other','versions':[]})
        with patch.object(registry,'remote',side_effect=[(fixture(),'old'),(concurrent,'new')]), \
             patch.object(registry,'gh',side_effect=[GitHubError('HTTP 409 conflict'),'']) as gh,patch.object(registry.time,'sleep'):
            registry.ensure_remote_plan('owner/repo',definition)
            body=json.loads(gh.call_args.kwargs['input_data'])
            updated=json.loads(base64.b64decode(body['content']))
            self.assertEqual(body['sha'],'new')
            self.assertEqual(registry.entry(updated,'other')['id'],'other')


class HistoryTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.git('init', '-b', 'main')
        self.git('config', 'user.name', 'Index test')
        self.git('config', 'user.email', 'index@example.test')

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.root, text=True, stderr=subprocess.PIPE).strip()

    def commit_index(self, index):
        (self.root / 'addons.json').write_text(registry.encode(index))
        self.git('add', '.')
        self.git('commit', '-m', 'index fixture')
        return self.git('rev-parse', 'HEAD')

    def diverge(self, before, main):
        self.commit_index(before)
        self.git('checkout', '-b', 'feature')
        (self.root / 'feature.txt').write_text('branch code change')
        self.commit_index(before)
        self.git('checkout', 'main')
        (self.root / 'main.txt').write_text('main change')
        tip = self.commit_index(main)
        self.git('checkout', 'feature')
        return tip

    def test_branch_ignores_publications_on_main_since_it_diverged(self):
        before = fixture()
        published = registry.register(before, 'fixture', 'addon_fixture_1.0.0', catalog())
        main = self.diverge(before, published)
        registry.validate_history(before, main, merge_base=True, root=self.root)
        # A main push that actually reverts publication must still be rejected.
        self.git('checkout', 'main')
        self.commit_index(before)
        with self.assertRaisesRegex(ValueError, 'immutable'):
            registry.validate_history(before, main, root=self.root)

    def test_branch_cannot_change_published_history_from_its_ancestor(self):
        published = registry.register(fixture(), 'fixture', 'addon_fixture_1.0.0', catalog())
        main = self.diverge(published, published)
        for change in ('revert', 'checksum'):
            with self.subTest(change=change):
                changed = fixture() if change == 'revert' else copy.deepcopy(published)
                if change == 'checksum':
                    changed['addons'][0]['versions'][0]['packages'][0]['sha256'] = 'b'*64
                self.commit_index(changed)
                with self.assertRaisesRegex(ValueError, 'immutable'):
                    registry.validate_history(changed, main, merge_base=True, root=self.root)

    def test_branch_can_add_a_new_plan_after_main_advances(self):
        before = fixture()
        published = registry.register(before, 'fixture', 'addon_fixture_1.0.0', catalog())
        main = self.diverge(before, published)
        definition = dict(before['addons'][0]['versions'][0], id='fixture', version='1.0.1')
        changed = registry.ensure_plan(before, definition)
        self.commit_index(changed)
        registry.validate_history(changed, main, merge_base=True, root=self.root)

    def test_main_allows_registration_of_a_planned_release(self):
        before = self.commit_index(fixture())
        published = registry.register(fixture(), 'fixture', 'addon_fixture_1.0.0', catalog())
        self.commit_index(published)
        registry.validate_history(published, before, root=self.root)


if __name__ == '__main__':
    unittest.main()
