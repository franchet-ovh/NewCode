#!/usr/bin/env python3
"""Route pushes/PRs once, and cancel only superseded test work."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
from urllib.parse import quote

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'release'))
from github_api import gh, api, GitHubError


def pages(repo, endpoint):
    output = gh('api', '--paginate', f'repos/{repo}/{endpoint}')
    decoder, offset, result = json.JSONDecoder(), 0, []
    while offset < len(output):
        if output[offset].isspace():
            offset += 1
            continue
        value, offset = decoder.raw_decode(output, offset)
        result.append(value)
    return result


def route(event_name, event, repo):
    if event_name == 'pull_request':
        pr = event['pull_request']
        return {'run': True, 'main': False, 'base': pr['base']['sha'], 'head': pr['head']['sha'],
                'same_repo': pr['head']['repo']['full_name'] == repo}
    ref = event.get('ref', '')
    if event.get('deleted'):
        return {'run': False, 'main': False, 'base': '', 'head': '', 'same_repo': True}
    main = ref == 'refs/heads/main'
    head, base = event['after'], event['before']
    if not main:
        branch = ref.removeprefix('refs/heads/')
        pulls = [p for page in pages(repo, 'pulls?state=open&per_page=100') for p in page]
        if any(p['head']['ref'] == branch and p['head']['repo'] and p['head']['repo']['full_name'] == repo for p in pulls):
            return {'run': False, 'main': False, 'base': base, 'head': head, 'same_repo': True}
        base = 'origin/main'
    return {'run': True, 'main': main, 'base': base, 'head': head, 'same_repo': True}


def ancestor(repo, older, newer):
    if older == newer:
        return True
    # Compare handles squash/rebase source SHAs even after the source branch is deleted.
    comparison = api(repo, f'compare/{quote(older, safe="")}...{quote(newer, safe="")}', missing=True)
    return comparison is not None and comparison['status'] in ('ahead', 'identical')


def integrated_heads(repo, event):
    before, after = event['before'], event['after']
    if not before.strip('0'):
        return {after}
    # List PR associations of commits introduced by this push, not every past merged PR.
    commits = subprocess.check_output(['git', 'rev-list', f'{before}..{after}'], text=True).splitlines()
    heads = {after}
    for commit in commits:
        for page in pages(repo, f'commits/{commit}/pulls?per_page=100'):
            for pull in page:
                if pull.get('merged_at') and pull['base']['ref'] == 'main':
                    heads.add(pull['head']['sha'])
    return heads


def cancel_superseded(repo, event_name, event, current_run):
    if event_name == 'pull_request':
        pr = event['pull_request']
        if not pr['head']['repo'] or pr['head']['repo']['full_name'] != repo:
            return []  # Fork token stays read-only; its push runs belong to another repository.
        heads = {pr['head']['sha']}
        branch = pr['head']['ref']
    else:
        heads = integrated_heads(repo, event)
        branch = None
    cancelled = []
    active = [page for status in ('queued', 'in_progress', 'waiting', 'pending', 'requested')
              for page in pages(repo, f'actions/workflows/test.yml/runs?status={status}&per_page=100')]
    seen = set()
    for page in active:
        for run in page['workflow_runs']:
            if run['id'] in seen:
                continue
            seen.add(run['id'])
            if str(run['id']) == str(current_run) or run['status'] == 'completed' or run['head_branch'] == 'main':
                continue
            if run['event'] not in ('push', 'pull_request'):
                continue
            if branch is not None and (run['event'] != 'push' or run['head_branch'] != branch):
                continue
            if not any(ancestor(repo, run['head_sha'], head) for head in heads):
                continue
            try:
                gh('api', f'repos/{repo}/actions/runs/{run["id"]}/cancel', '--method', 'POST')
                cancelled.append(run['id'])
            except GitHubError as error:
                if error.status not in (404, 409):
                    raise
    return cancelled


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=['route', 'cancel'])
    args = parser.parse_args()
    event = json.loads(Path(os.environ['GITHUB_EVENT_PATH']).read_text())
    name, repo = os.environ['GITHUB_EVENT_NAME'], os.environ['GITHUB_REPOSITORY']
    if args.command == 'route':
        result = route(name, event, repo)
        if os.environ.get('GITHUB_OUTPUT'):
            with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
                for key, value in result.items():
                    output.write(f'{key}={str(value).lower() if isinstance(value, bool) else value}\n')
    else:
        result = {'cancelled_runs': cancel_superseded(repo, name, event, os.environ['GITHUB_RUN_ID'])}
    print(json.dumps(result))
    if os.environ.get('GITHUB_STEP_SUMMARY'):
        with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as output:
            output.write('Routing/cancellation: `' + json.dumps(result) + '`\n')


if __name__ == '__main__':
    main()
