#!/usr/bin/env python3
"""Find passing PR test evidence for the exact tree pushed to main."""
from io import BytesIO
import json
import os
from pathlib import Path
import re
import subprocess
import zipfile

from routing import GitHubError, ancestor, api, pages


def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()


def successful_attempt(run, repo, head):
    return (
        run['path'].split('@', 1)[0] == '.github/workflows/test.yml'
        and run['event'] == 'pull_request'
        and run['status'] == 'completed'
        and run['conclusion'] == 'success'
        and run['head_sha'] == head
        and (run['head_repository'] or {}).get('full_name') == repo
        and type(run['id']) is int
        and type(run['run_attempt']) is int
        and run['run_attempt'] > 0
    )


def download_record(repo, artifact_id):
    archive = subprocess.check_output(
        ['gh', 'api', f'repos/{repo}/actions/artifacts/{artifact_id}/zip'], timeout=20,
    )
    with zipfile.ZipFile(BytesIO(archive)) as bundle:
        entries = bundle.infolist()
        if len(entries) != 1 or entries[0].filename != 'pr-test-record.json' or entries[0].file_size > 4096:
            return None
        return json.loads(bundle.read(entries[0]))


def find_reusable_run(repo, event, image, has_releases):
    if has_releases or not image or event.get('ref') != 'refs/heads/main':
        return None
    if any(event.get(flag) is not False for flag in ('created', 'deleted', 'forced')):
        return None
    before, after = event['before'], event['after']
    if not all(re.fullmatch(r'[0-9a-f]{40}', sha) and sha.strip('0') for sha in (before, after)):
        return None
    parents = git('show', '-s', '--format=%P', after).split()
    if not parents or parents[0] != before or len(parents) > 2:
        return None

    # Require the push tip to be the recorded result of exactly one PR merge.
    pulls = [pull for page in pages(repo, f'commits/{after}/pulls?per_page=100') for pull in page
             if pull['merged_at'] and pull['base']['ref'] == 'main'
             and pull['merge_commit_sha'] == after]
    if len(pulls) != 1:
        return None
    pull = pulls[0]
    if any((pull[side]['repo'] or {}).get('full_name') != repo for side in ('base', 'head')):
        return None
    head = pull['head']['sha']
    if not re.fullmatch(r'[0-9a-f]{40}', head) or (len(parents) == 2 and parents[1] != head):
        return None
    if not ancestor(repo, before, head):
        return None

    expected = dict(pr=pull['number'], base=before, head=head,
                    tree=git('rev-parse', f'{after}^{{tree}}'), image=image)
    runs = f'actions/workflows/test.yml/runs?event=pull_request&status=success&head_sha={head}&per_page=100'
    for run in api(repo, runs)['workflow_runs']:
        if not successful_attempt(run, repo, head):
            continue
        run_id, attempt = run['id'], run['run_attempt']
        artifact_name = f'pr-test-record-{attempt}'
        endpoint = f'actions/runs/{run_id}/artifacts?name={artifact_name}'
        artifacts = api(repo, endpoint)
        if artifacts['total_count'] != 1 or len(artifacts['artifacts']) != 1:
            continue
        artifact = artifacts['artifacts'][0]
        if (artifact['name'] != artifact_name or artifact['expired'] is not False
                or type(artifact['id']) is not int or not 0 < artifact['size_in_bytes'] <= 8192):
            continue
        if download_record(repo, artifact['id']) != {**expected, 'attempt': attempt}:
            continue

        # A rerun may have started while the artifact was being fetched.
        current = api(repo, f'actions/runs/{run_id}')
        if successful_attempt(current, repo, head) and (current['id'], current['run_attempt']) == (run_id, attempt):
            return run_id, attempt
    return None


def main():
    event = json.loads(Path(os.environ['GITHUB_EVENT_PATH']).read_text())
    repo = os.environ['GITHUB_REPOSITORY']
    try:
        reused = find_reusable_run(repo, event, os.environ['CI_IMAGE'], os.environ['HAS_RELEASES'] != 'false')
    except (GitHubError, subprocess.SubprocessError, OSError, ValueError, KeyError, TypeError,
            AttributeError, zipfile.BadZipFile, RuntimeError) as error:
        # Keep lookup failures out of the required checks and avoid logging API payloads.
        print(f'PR test evidence unavailable ({type(error).__name__}).')
        return
    if reused:
        run_id, attempt = reused
        url = f"{os.environ['GITHUB_SERVER_URL']}/{repo}/actions/runs/{run_id}/attempts/{attempt}"
        with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
            output.write(f'reused_run={url}\n')


if __name__ == '__main__':
    main()
