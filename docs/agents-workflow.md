# Focus Editor Agents Addon Workflow

Agents asks the GitHub addon for eligible issues in the selected repository, queues them, and starts jobs as worker slots become available. The configured Codex or OpenCode harness does the planning and coding. The usual path is **label the issue → review the plan → approve implementation → review the pull request**. Each step leaves a different signal in GitHub or the Agents panel.

## Set up the queue

1. In **Addon Management**, open the installation details for **Agents** and select an **IA Harness**. The choice is saved per workspace. Enable and authenticate that harness, and make sure it can load its model catalog.

2. Open the **GitHub** addon and select the repository with the issue. The GitHub connection needs permission to read the issue and write comments, labels, and pull requests. If the panel says **Enable issue queue**, click it. **Pause issue queue** is the control shown when the queue is enabled.

3. Keep the editor running. Agents refreshes the issue queue every five minutes, including when its panel is hidden. **Sync issue queue now** in GitHub requests an immediate refresh. Planning, implementation, and automatic repair share the configured worker limit across editor instances. The default is one worker.

## From issue to pull request

| What you do | What you should see |
| --- | --- |
| Add `ai:ready` to an open issue in the selected repository. Create that label in GitHub if the repository doesn't have it yet. | A planning job appears in **Agents**. It reads the existing checkout in Plan mode. Its job card shows **Planning · no worktree**. |
| Wait for the plan, then review it. | The GitHub addon posts a plan comment, creates any missing model, thinking, or approval labels, and applies `ai:model:<model ID>` and `ai:level:<effort ID>`. The planning job shows `planned`. |
| Add `ai:validated` once you approve the plan. Keep exactly one supported model label and one supported thinking label. `ai:level:default` selects the backend default. | A separate implementation job pushes an empty starter commit from the configured PR base and opens a draft on branch `ai/issue-<number>`. Agents records the draft and starts the implementation and checks in an isolated worktree on the Codex or OpenCode addon server. In a Dev Container, the server and worktree run inside the container. |
| Review the pull request. | When implementation returns a ready result, the GitHub addon verifies eligibility, commits the work, fetches the configured PR base, and rebases the implementation, dropping the empty starter commit. It pushes only if the remote still has the recorded head, then updates the same draft with validation details and `Closes #<number>` and marks it ready for review. Keep the issue open and retain `ai:validated` through publication. |

Validated issues take priority, with the oldest eligible issue first within each stage. The queue checks retained job records, the conventional issue branch, and GitHub-linked PRs to avoid duplicates. A fresh implementation waits for its planning job to reach `planned`. For manual dispatch, open the GitHub issue details and choose **Run unattended in an isolated worktree (Agents)** with an implementation mode.

## Clarifications and merge

- **Workflow labels.** The GitHub addon applies `ai:running` during job execution and removes it when execution stops. After successful implementation and publication, the issue drops out of the addon’s issue list. The open GitHub issue can still be viewed on GitHub, and the Agents panel retains the job under **Show finished jobs**.
- **Clarification.** The GitHub addon posts the question and applies `ai:asking`. Reply on the issue using the account that queued the phase through `ai:ready` or `ai:validated`, or the GitHub account connected when you started a manual isolated job. The addon checks every five minutes and uses the first subsequent comment from that account. It clears `ai:asking` and resumes the saved session when the worker is available. If the launcher’s account was unavailable, enter the reply in **Additional instructions for retry (optional)** and click **Retry / resume**.

- **Conflict repair.** Keep the issue open with `ai:validated`. Agents can repair a conflict on the tracked PR or adopt a single open same-repository PR and use its head and base branches. Resolve ambiguous PR links and fork heads manually. The host checks the PR and issue again before pushing a verified fast-forward repair. Stale heads and permission failures retain the worktree for recovery. Three automatic repair attempts are allowed.
- **Check repair.** Add `ai:fix_tests` to an open issue with `ai:validated` and a tracked GitHub PR. Agents polls the current PR head and waits for all checks to finish before starting a repair. Workers stay available to other jobs during that wait. Agents rechecks the new head after a repair push. Review and merge the PR yourself when ready.
- **Automatic merge.** Add `ai:auto-merge` or `ai:automerge` to opt into automatic squash merge once GitHub checks and protections permit it. Agents adds `ai:fix_tests` to the issue. If the base advances, Agents rebases and pushes with a lease, then waits for checks on the new head. Remove the auto-merge label to stop new merge requests and behind-branch repairs. Remove `ai:fix_tests` as well to stop check repair.

## Find where an issue stopped

When Agents starts with the GitHub addon enabled, it checks saved GitHub issues across workspaces. For each issue GitHub confirms is closed, Agents removes both local job phases, their saved harness sessions, and any worktree that no editor is using. Startup cleanup discards local changes and untracked files in those worktrees automatically. If the issue state is unavailable or cleanup is blocked, Agents keeps the entry. Once cleanup is safe, use **Delete issue…** or **Retry deletion…**, or restart Agents to check again.

| Symptom | Where to look |
| --- | --- |
| No job appears after a queue check | Confirm the selected repository, queue status, harness and label. Open **Queued** in Agents to see issues waiting for a worker slot. A retained job for the same issue or an existing PR for `ai/issue-<number>` can prevent a new dispatch. |
| GitHub has a plan comment but coding hasn’t started | Check that the plan job says `planned` and that the issue has `ai:validated` plus exactly one supported model and thinking label. A comment can appear before the label or job-state update succeeds. |
| The job is blocked or interrupted | Read the job message and **Result and validation**. On the next refresh, Agents checks whether a communication failure or harness outage has cleared. After quota depletion, it asks the original harness to confirm available quota before resuming. Use **Retry / resume** after addressing a manual blocker or when the harness cannot verify quota. A ready result can retry publication. If the push is rejected or the rebase leaves no changes, the draft and worktree are retained. If the worktree changed after validation, use **Re-run coding and checks**. |
| The PR exists but its job disappeared from the panel | Turn on **Show finished jobs** to see retained jobs in `published` and `merged` states. Jobs removed by startup cleanup no longer appear. |

Open **Logs → Addons** and look for entries from both **GitHub** and **Agents**. On a default Linux installation, the host log is `~/.local/share/focus-editor/logs/launch.log`. Search for `session started` or `worker started` to confirm that Agents launched a job. Agents shows queue refresh errors and the reason a retained job is waiting for recovery.

These clarification comments and queue diagnostics come from the current source checkout. If your installed build predates those changes, it can lack these signals. If **Configure harness…** in the Agents panel does nothing, use the working entry point in **Addon Management → Agents**. [Harness configuration issue #145](https://github.com/franchet-ovh/NewCode/issues/145)
