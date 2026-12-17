"""Exercise shared setup with fake tools; no packages or toolchains are changed."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class SetupTests(unittest.TestCase):
    def configure(self, target, builder, host):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / 'bin'
            binary.mkdir()
            stub = binary / 'stub'
            stub.write_text(f'#!{sys.executable}\n' + '''import json, os, sys
from pathlib import Path
name = Path(sys.argv[0]).name
with open(os.environ['SETUP_LOG'], 'a') as log:
    log.write(json.dumps([name, *sys.argv[1:]]) + '\\n')
if name == 'id': print('0')
if name == 'rustc': print('host: ' + os.environ['SETUP_HOST'])
if name == 'find': print('/mock/MacOSX13.3.sdk')
''')
            stub.chmod(0o755)
            for name in ('id', 'apt-get', 'rustc', 'rustup', 'find', 'o64-clang', 'o64-clang++', 'oa64-clang', 'oa64-clang++'):
                (binary / name).symlink_to(stub)
            env = dict(os.environ, PATH=f'{binary}:{os.environ["PATH"]}',
                       CARGO_HOME=str(root / 'cargo'), RUNNER_TEMP=str(root),
                       GITHUB_ENV=str(root / 'env'), GITHUB_PATH=str(root / 'path'),
                       SETUP_LOG=str(root / 'commands'), SETUP_HOST=host)
            result = subprocess.run(['bash', 'scripts/ci/setup.sh', target, 'editor', str(builder).lower()],
                                    cwd=ROOT, env=env, capture_output=True, text=True)
            values = dict(line.split('=', 1) for line in (root / 'env').read_text().splitlines()) if (root / 'env').exists() else {}
            commands = [json.loads(line) for line in (root / 'commands').read_text().splitlines()]
            return result, values, commands

    def test_darwin_linkers_and_host_tools_use_the_matching_linux_architecture(self):
        for architecture, compiler in (('x86_64', 'o64-clang'), ('aarch64', 'oa64-clang')):
            target = f'{architecture}-apple-darwin'
            host = f'{architecture}-unknown-linux-gnu'
            result, env, commands = self.configure(target, True, host)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(env[f'CARGO_TARGET_{target.upper().replace("-", "_")}_LINKER'], compiler)
            self.assertEqual(env['CARGO_BUILD_TARGET'], host)
            self.assertEqual(env['MACOSX_DEPLOYMENT_TARGET'], '11.0')
            self.assertEqual(env['SDKROOT'], '/mock/MacOSX13.3.sdk')

    def test_host_musl_uses_native_linker_and_mismatched_cpus_fail(self):
        result, env, _ = self.configure('aarch64-unknown-linux-musl', False, 'aarch64-unknown-linux-gnu')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(env['CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER'], 'musl-gcc')
        result, _, _ = self.configure('aarch64-apple-darwin', True, 'x86_64-unknown-linux-gnu')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('matching Linux CPU host', result.stderr)


if __name__ == '__main__':
    unittest.main()
