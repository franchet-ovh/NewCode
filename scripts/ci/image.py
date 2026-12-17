#!/usr/bin/env python3
"""Emit the pinned public cross-builder used by every component job."""
import argparse
import os

# Bookworm keeps GNU builds compatible with Ubuntu 24.04. Upgrading to the
# Trixie-based 2.x image requires a separate runtime compatibility review.
IMAGE = ('docker.io/joseluisq/rust-linux-darwin-builder:1.89@'
         'sha256:a3e69706ba273c08a23ab76be5c2d98a9075c33c2504e4fb17d36a64ae713ff2')
RUST_VERSION = '1.99.1'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=('resolve',))
    parser.parse_args()
    print(IMAGE)
    if os.environ.get('GITHUB_OUTPUT'):
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            output.write(f'image={IMAGE}\n')
    if os.environ.get('GITHUB_STEP_SUMMARY'):
        with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as summary:
            summary.write(f'Cross-build environment: `{IMAGE}`; Rust {RUST_VERSION}.\n'
                          'Linux tests execute natively; Darwin tests are compile-only.\n')


if __name__ == '__main__':
    main()
