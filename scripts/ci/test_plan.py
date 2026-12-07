"""Exercise real Git ranges: release selection is independent of test selection."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from changes import plan, select


class PlanTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.git('init', '-b', 'main')
        self.git('config', 'user.name', 'CI test')
        self.git('config', 'user.email', 'ci@example.test')
        self.project('', 'focus-editor')
        self.project('addons/first', 'focus-addon-first', addon='first')
        self.project('addons/second', 'focus-addon-second', addon='second', workspace=True)
        self.project('crates/shared', 'shared')
        (self.root / 'addons.json').write_text(json.dumps({'schema': 1, 'addons': []}))
        self.base = self.commit()

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.root, text=True, stderr=subprocess.PIPE).strip()

    def commit(self):
        self.git('add', '.')
        self.git('commit', '-m', 'fixture')
        return self.git('rev-parse', 'HEAD')

    def project(self, path, name, version='1.0.0', addon=None, workspace=False):
        directory = self.root / path
        directory.mkdir(parents=True, exist_ok=True)
        (directory / 'Cargo.toml').write_text(f'[package]\nname="{name}"\nversion="{version}"\n')
        (directory / 'Cargo.lock').write_text(f'version=4\n[[package]]\nname="{name}"\nversion="{version}"\n')
        if addon:
            (directory / 'addon.toml').write_text(f'id="{addon}"\nname="{addon}"\ncategory="Test"\nversion="{version}"\nprotocol=1\neditor_version_req=">=1.0.0, <2.0.0"\nexecutable="program"\nicon="icon.png"\nexecution="{"workspace" if workspace else "host"}"\n')

    def result(self, main=True):
        return plan(self.base, main=main, root=self.root)

    def test_code_and_dependency_changes_never_release_old_plans(self):
        (self.root / 'addons.json').write_text(json.dumps({'schema': 1, 'addons': [{
            'id': 'first', 'path': 'addons/first', 'versions': [{
                'version': '1.0.0', 'release': 'addon_first_1.0.0', 'status': 'planned',
                'protocol': 1, 'editor_version_req': '>=1.0.0, <2.0.0', 'packages': []}]}]}))
        self.base = self.commit()
        (self.root / 'addons/first/code.rs').write_text('changed')
        self.commit()
        result = self.result()
        self.assertFalse(result['has_releases'])
        self.assertEqual({m['component'] for m in result['matrix']['include']}, {'first'})
        self.assertEqual(len(result['matrix']['include']), 4)
        self.assertFalse(result['container'])
        self.base = self.git('rev-parse', 'HEAD')
        with (self.root / 'addons/first/Cargo.toml').open('a') as output:
            output.write('[dependencies]\nserde="1"\n')
        self.commit()
        self.assertFalse(self.result()['has_releases'])

    def test_version_bumps_release_only_main_and_only_changed_components(self):
        self.project('addons/second', 'focus-addon-second', '1.0.1', addon='second', workspace=True)
        self.project('', 'focus-editor', '1.1.0')
        self.commit()
        self.assertFalse(self.result(main=False)['has_releases'])
        result = self.result()
        self.assertEqual({r['tag'] for r in result['releases']['include']}, {'v1.1.0', 'addon_second_1.0.1'})
        self.assertEqual(len(result['matrix']['include']), 10)  # 4 native editor + 6 workspace addon
        self.assertTrue(all(m['release'] for m in result['matrix']['include']))
        expected = {'linux_amd64': 3, 'linux_arm64': 3, 'macos_amd64': 2, 'macos_arm64': 2}
        grouped = []
        for platform, count in expected.items():
            rows = result[f'{platform}_matrix']['include']
            self.assertTrue(result[f'has_{platform}_checks'])
            self.assertEqual(len(rows), count)
            for row in rows:
                self.assertEqual('apple' in row['target'], platform.startswith('macos'))
                self.assertEqual(row['target'].startswith('aarch64'), platform.endswith('arm64'))
            grouped.extend(rows)
        self.assertCountEqual(grouped, result['matrix']['include'])

    def test_mixed_push_tests_code_changes_but_packages_only_version_bumps(self):
        self.project('', 'focus-editor', '1.0.1')
        (self.root / 'addons/first/code.rs').write_text('changed')
        self.commit()
        result = self.result()
        self.assertEqual([r['component'] for r in result['releases']['include']], ['editor'])
        self.assertEqual({m['component'] for m in result['matrix']['include'] if m['release']}, {'editor'})
        self.assertEqual({m['component'] for m in result['matrix']['include'] if not m['release']}, {'first'})

    def test_compatibility_and_lockfile_only_edits_do_not_publish(self):
        path = self.root / 'addons/first/addon.toml'
        path.write_text(path.read_text().replace('>=1.0.0, <2.0.0', '>=1.1.0, <2.0.0'))
        with (self.root / 'Cargo.lock').open('a') as lock:
            lock.write('[[package]]\nname="dependency"\nversion="1.0.0"\n')
        self.commit()
        result = self.result()
        self.assertFalse(result['has_releases'])
        self.assertEqual({m['component'] for m in result['matrix']['include']}, {'first', 'editor'})

    def test_index_only_and_docs_only_have_no_rust_matrix_or_release(self):
        (self.root / 'addons.json').write_text('{"schema":1,"addons":[]}\n')
        self.commit()
        result = self.result()
        self.assertTrue(result['tooling'])
        self.assertFalse(result['has_checks'])
        self.assertFalse(result['has_releases'])
        for platform in ('linux_amd64', 'linux_arm64', 'macos_amd64', 'macos_arm64'):
            self.assertFalse(result[f'has_{platform}_checks'])
            self.assertEqual(result[f'{platform}_matrix'], {'include': []})
        self.base = self.git('rev-parse', 'HEAD')
        (self.root / 'README.md').write_text('documentation')
        self.commit()
        self.assertFalse(self.result()['has_checks'])

    def test_first_addon_version_is_a_release_request(self):
        self.project('addons/new', 'new', '0.1.0', addon='new')
        self.commit()
        self.assertEqual([r['component'] for r in self.result()['releases']['include']], ['new'])

    def test_mismatch_and_decrease_fail_before_publication(self):
        self.project('addons/first', 'focus-addon-first', '0.9.0', addon='first')
        self.commit()
        with self.assertRaisesRegex(ValueError, 'decrease'):
            self.result()
        self.project('addons/first', 'focus-addon-first', '1.0.1', addon='first')
        (self.root / 'addons/first/addon.toml').write_text((self.root / 'addons/first/addon.toml').read_text().replace('1.0.1', '1.0.0'))
        self.commit()
        with self.assertRaisesRegex(ValueError, 'versions differ'):
            self.result()

    def test_invalid_main_base_fails_closed_and_branch_falls_back_to_tests(self):
        with self.assertRaisesRegex(ValueError, 'Cannot establish'):
            plan('missing', main=True, root=self.root)
        result = plan('missing', main=False, root=self.root)
        self.assertTrue(result['has_checks'])
        self.assertFalse(result['has_releases'])

    def test_empty_range_is_empty_and_skills_count_as_code(self):
        self.assertFalse(self.result()['has_checks'])
        selected, tooling = select(['addons/first/skills/solve-issue/SKILL.md'], self.root)
        self.assertEqual(selected, ['first'])
        self.assertFalse(tooling)

    def test_crates_select_every_consumer_even_without_a_dependency_edge(self):
        (self.root / 'crates/shared/code.rs').write_text('changed')
        self.commit()
        result = self.result()
        self.assertEqual({m['component'] for m in result['matrix']['include']}, {'editor', 'shared', 'first', 'second'})
        self.assertFalse(result['has_releases'])

    def test_multiple_branch_commits_and_squashed_main_push_include_full_diff(self):
        (self.root / 'addons/first/code.rs').write_text('first')
        self.commit()
        (self.root / 'src').mkdir()
        (self.root / 'src/code.rs').write_text('second')
        self.commit()
        self.assertEqual({m['component'] for m in self.result()['matrix']['include']}, {'first', 'editor'})
