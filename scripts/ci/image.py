#!/usr/bin/env python3
"""Resolve the image matching this checkout; bootstrap safely when it is unavailable."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import sys
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parents[2]
INPUTS = ('.github/ci/Dockerfile', '.github/ci/smoke.sh', 'scripts/install-zig.py')
ACCEPT = 'application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json'


def image_tag(repository, root=ROOT):
    if not re.fullmatch(r'[A-Za-z0-9_-]+/[A-Za-z0-9_.-]+', repository):
        raise ValueError('Expected an owner/repository identifier')
    digest = hashlib.sha256()
    for name in INPUTS:
        data = (root / name).read_bytes()
        digest.update(name.encode() + b'\0' + len(data).to_bytes(8, 'big') + data)
    return f'ghcr.io/{repository.lower()}-ci:v1-{digest.hexdigest()[:20]}'


def resolve(repository, root=ROOT, opener=urlopen):
    tagged = image_tag(repository, root)
    name, tag = tagged.removeprefix('ghcr.io/').split(':', 1)
    try:
        # Anonymous pulls keep fork PRs independent of package credentials.
        query = urlencode({'service': 'ghcr.io', 'scope': f'repository:{name}:pull'})
        with opener(Request(f'https://ghcr.io/token?{query}'), timeout=15) as response:
            token = json.load(response)['token']
        request = Request(f'https://ghcr.io/v2/{name}/manifests/{tag}', headers={
            'Authorization': f'Bearer {token}', 'Accept': ACCEPT})
        with opener(request, timeout=15) as response:
            data = response.read(1024 * 1024 + 1)
            digest = response.headers.get('Docker-Content-Digest', '')
        if len(data) > 1024 * 1024 or not re.fullmatch(r'sha256:[0-9a-f]{64}', digest):
            raise ValueError('Invalid registry manifest or digest')
        if digest != 'sha256:' + hashlib.sha256(data).hexdigest():
            raise ValueError('Registry manifest does not match its digest')
        manifest = json.loads(data)
        platforms = {(entry.get('platform', {}).get('os'), entry.get('platform', {}).get('architecture'))
                     for entry in manifest['manifests']}
        if not {('linux', 'amd64'), ('linux', 'arm64')}.issubset(platforms):
            raise ValueError('The CI image must include both native Linux architectures')
        return f'ghcr.io/{name}@{digest}'
    except (HTTPError, URLError, TimeoutError, ValueError, KeyError, TypeError, OSError):
        print('Matching public CI image unavailable; using normal tool installation. '
              'Publish the CI image and make its GHCR package public to enable reuse.', file=sys.stderr)
        return ''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=('tag', 'resolve'))
    parser.add_argument('--repository', default=os.environ.get('GITHUB_REPOSITORY', ''))
    args = parser.parse_args()
    image = image_tag(args.repository) if args.command == 'tag' else resolve(args.repository)
    print(image)
    if args.command == 'resolve' and os.environ.get('GITHUB_OUTPUT'):
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            output.write(f'image={image}\n')
    if args.command == 'resolve' and os.environ.get('GITHUB_STEP_SUMMARY'):
        with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as summary:
            summary.write(f'Linux build environment: `{image}`\n' if image else
                          'Linux build environment: normal installation (matching public CI image unavailable).\n')


if __name__ == '__main__':
    main()
