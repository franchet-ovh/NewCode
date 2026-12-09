#!/usr/bin/env python3
"""Preview or remove editor and addon releases, tags, and catalog versions."""
import argparse
import base64
from collections import defaultdict
import json
import re
import sys
from urllib.parse import quote

from addon_index import ROOT, remote, validate
from addon_release import manifests, stable
from github_api import GitHubError, api, gh
from prepare_version import release_version
from publish_addon import release_pages
from release_addon import DEFAULT_REPO


def catalog_removals(index, tags):
    removed = set()
    addons = []
    for addon in index['addons']:
        versions = []
        for version in addon['versions']:
            if version['release'] in tags:
                removed.add(version['release'])
            else:
                versions.append(version)
        addons.append(dict(addon, versions=versions))
    return validate(dict(index, addons=addons)), removed


def update_catalog(repo, index, blob_sha):
    body = {
        'message': 'chore: remove addon release versions',
        'branch': 'main',
        'sha': blob_sha,
        'content': base64.b64encode((json.dumps(index, indent=2) + '\n').encode()).decode(),
    }
    try:
        gh('api', f'repos/{repo}/contents/addons.json', '--method', 'PUT', '--input', '-',
           input_data=json.dumps(body))
    except GitHubError as error:
        raise RuntimeError(f'Catalog update failed. Release and tag deletion has not started. {error}') from error


def delete(repo, endpoint, lookup, missing_statuses):
    try:
        gh('api', f'repos/{repo}/{endpoint}', '--method', 'DELETE')
    except GitHubError as error:
        if error.status not in missing_statuses or api(repo, lookup, missing=True) is not None:
            raise


def remove_targets(repo, tags, releases, refs):
    failed = False
    for tag in sorted(tags):
        step = 'release deletion'
        try:
            for release_id in sorted(releases.get(tag, ())):
                endpoint = f'releases/{release_id}'
                delete(repo, endpoint, endpoint, (404,))
            step = 'tag deletion'
            if tag in refs:
                escaped = quote(tag, safe='')
                delete(repo, f'git/refs/tags/{escaped}', f'git/ref/tags/{escaped}', (404, 422))
        except GitHubError as error:
            print(f'{tag}: {step} failed: {error}', file=sys.stderr)
            failed = True
        else:
            print(f'{tag}: removal complete')
    return int(failed)


def run(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('versions', nargs='+', metavar='VERSION')
    parser.add_argument('--editor', action='store_true', help='Select editor releases')
    parser.add_argument('--addon', action='append', default=[], metavar='NAME',
                        help='Select an exact addon ID (repeatable)')
    parser.add_argument('--all-addons', action='store_true', help='Select all known addons')
    parser.add_argument('--apply', action='store_true', help='Perform remote writes (default: preview)')
    parser.add_argument('--repo', default=DEFAULT_REPO, help=f'GitHub owner/repo (default: {DEFAULT_REPO})')
    args = parser.parse_intermixed_args(argv)
    with_addons = bool(args.addon or args.all_addons)
    if not (args.editor or with_addons):
        parser.error('select at least one of --editor, --addon NAME, or --all-addons')
    if not re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', args.repo):
        parser.error('--repo must be owner/repo')
    versions = {release_version(version) for version in args.versions}
    if with_addons:
        for version in sorted(versions):
            stable(version)

    # Listing releases includes drafts visible to the authenticated credential.
    releases = defaultdict(set)
    for page in release_pages(args.repo):
        for release in page:
            releases[release['tag_name']].add(release['id'])
    prefixes = (['v'] if args.editor else []) + (['addon_'] if with_addons else [])
    refs = {ref['ref'].removeprefix('refs/tags/') for prefix in prefixes
            for ref in api(args.repo, f'git/matching-refs/tags/{prefix}')}

    tags = {f'v{version}' for version in versions} if args.editor else set()
    removed = set()
    if with_addons:
        index, blob_sha = remote(args.repo)
        known = {manifest['id'] for _, manifest in manifests(ROOT)}
        known.update(addon['id'] for addon in index['addons'])
        # A retired addon may survive only as a release or as a tag after a partial removal.
        for tag in releases.keys() | refs:
            match = re.fullmatch(r'addon_([A-Za-z0-9_-]+)_[0-9]+\.[0-9]+\.[0-9]+', tag)
            if match:
                known.add(match[1])
        selected = set(args.addon)
        if unknown := selected - known:
            parser.error(f"unknown addon IDs: {', '.join(sorted(unknown))}")
        if args.all_addons:
            selected = known
        addon_tags = {f'addon_{addon}_{version}' for addon in selected for version in versions}
        updated, removed = catalog_removals(index, addon_tags)
        tags.update(addon_tags)

    print(f"{'Applying' if args.apply else 'Previewing'} release removal in {args.repo}")
    for tag in sorted(tags):
        actions = []
        if tag in removed:
            actions.append('remove catalog version')
        if tag in releases:
            actions.append('delete GitHub release')
        if tag in refs:
            actions.append('delete tag')
        print(f"{tag}: {', '.join(actions) or 'already absent'}")
    if not args.apply:
        return 0
    if removed:
        update_catalog(args.repo, updated, blob_sha)
    return remove_targets(args.repo, tags & (releases.keys() | refs), releases, refs)


def main(argv=None):
    try:
        return run(argv)
    except KeyboardInterrupt:
        print('\nRemoval interrupted. Rerun to check for remaining targets.', file=sys.stderr)
        return 130
    except (RuntimeError, ValueError, KeyError, TypeError, OSError) as error:
        print(f'Error: {error}', file=sys.stderr)
        return 1


if __name__ == '__main__':
    sys.exit(main())
