#!/usr/bin/env python3
"""Run target checks; Darwin binaries are compiled and never executed on Linux."""
import argparse
import os
from pathlib import Path
import sys

from changes import ROOT, projects
from run_bounded import run


def phases(component, target, run_tests=True, build_release=False):
    project = projects(ROOT)[component]
    common = ['--locked', '--manifest-path', str(project), '--target-dir', str(ROOT / 'target'),
              '--target', target]
    result = [('Formatting', 300, ['cargo', 'fmt', '--check', '--manifest-path', str(project)]),
              ('Clippy', 1200, ['cargo', 'clippy', '--all-targets', *common, '--', '-D', 'warnings'])]
    if run_tests:
        result.append(('Compile tests', 1200, ['cargo', 'test', '--no-run', *common]))
        if target.endswith('-apple-darwin'):
            result[-1] = ('Darwin tests (compile-only)', *result[-1][1:])
        else:
            result.append(('Run tests', 300, ['cargo', 'test', *common, '--', '--nocapture']))
    if build_release:
        command = (['cargo', 'build', '--locked', '--release', '--bins', '--target', target, '--timings']
                   if component == 'editor' else
                   [sys.executable, str(ROOT / 'scripts/addons.py'), '--release', '--target', target, '--addon', component])
        result.append(('Build release', 2400, command))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--component', required=True, choices=projects(ROOT))
    parser.add_argument('--target', required=True)
    parser.add_argument('--run-tests', choices=('true', 'false'), default='true')
    parser.add_argument('--build-release', choices=('true', 'false'), default='false')
    args = parser.parse_args()
    # The upstream image requests static pkg-config libraries globally. Desktop
    # GNU builds must use the distribution's dynamic GUI libraries instead.
    os.environ.pop('PKG_CONFIG_ALL_STATIC', None)
    for name, timeout, command in phases(args.component, args.target, args.run_tests == 'true', args.build_release == 'true'):
        print(f'::group::{name}', flush=True)
        status = run(command, timeout, name, Path('target/ci-diagnostics') / args.target / args.component)
        print('::endgroup::', flush=True)
        if status:
            return status
    return 0


if __name__ == '__main__':
    sys.exit(main())
