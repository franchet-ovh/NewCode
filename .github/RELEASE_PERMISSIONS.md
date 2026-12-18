# Release permissions

`test.yml` tests affected components on pushes and pull requests. Only a main
push that increases a committed editor or addon version can publish through
that workflow. Version preparation for main-push publication goes through a
pull request.

`release-editor.yml` accepts manual dispatches from main. Its preparation job
uses `release-version` and job-scoped `contents: write` to enumerate draft
releases. It saves the detached version commit as a workflow artifact. The
read-only build jobs check and package that commit. After all four pass, the
publish job uses the same environment and its own write token to push the
version tag and publish the verified draft. The tag is the only ref written.

Test jobs have read-only permissions. The cancellation job alone receives
`actions: write` to stop superseded branch runs when a PR opens or their work
reaches main. Fork PRs do not run that job. Publication uses `GITHUB_TOKEN` with
`contents: write` for immutable tags, draft releases, and verified assets.

Architecture publish jobs in `platform-publish.yml` use the `release-version` environment. Each waits only for its own target checks and shared tooling; Darwin checks compile tests without running them on Linux; CI summary does not gate publication. Its deployment rules
must allow the exact **Branch** `main`; a tag rule such as `*` does not allow
branch runs. Environment approvals, if configured, happen after the corresponding architecture tests/builds.
Editor publication requires no App credential.

Addon release preparation and publication use a dedicated GitHub App installed
only on `NewCode`, with repository **Contents: read and write** and
**Pull requests: read and write** permissions (plus mandatory Metadata read).
The environment stores the `RELEASE_APP_CLIENT_ID` variable and
`RELEASE_APP_PRIVATE_KEY` secret. The **Release addon** workflow mints a
short-lived installation token with both write permissions to create the branch
and PR and trigger the normal PR checks. A maintainer merges the PR through the
protected flow after review and checks.

Addon publication mints a separate token scoped to Contents write and passes it
to the addon plan and registration steps. Those steps update `addons.json` on
main using file-SHA conflict checks and retries to preserve concurrent records.
Index-only pushes run checks without scheduling another release. Both tokens are
revoked when their jobs end. Build jobs receive no App credential.

The private key can also be stored as a repository secret. Each publish caller
explicitly passes that secret to the reusable workflow; a key configured in the
`release-version` environment takes precedence. Editor-only releases do not
require the key.

Two rulesets protect `refs/heads/main`:

- `main` retains deletion and force-push protection, Code Quality checks, and
  Copilot reviews, with no bypass actors.
- `main - pull requests` retains pull-request requirements and allows only the
  release App to bypass them, using an Integration actor with mode `always`.
  Normal users and workflow tokens still need a pull request.

GitHub rulesets cannot limit an App bypass by workflow name or changed file.
The environment restricts credential access; the plan and registration helpers
write only `addons.json`. Workflow/script changes use ordinary pull requests.

## Setup

1. Register a private GitHub App in the organization, disable webhooks, grant
   repository Contents and Pull requests read/write, and install it only on
   `NewCode`. For an existing installation, grant Pull requests read/write and
   approve the updated permissions for the installation.
2. Set its Client ID and private key in the `release-version` environment:

   ```sh
   gh variable set RELEASE_APP_CLIENT_ID --repo franchet-ovh/NewCode --env release-version --body '<client-id>'
   gh secret set RELEASE_APP_PRIVATE_KEY --repo franchet-ovh/NewCode --env release-version < /path/to/private-key.pem
   ```

3. Allow the **Branch** `main` in the environment. Add the App to the bypass
   list of `main - pull requests` with mode `always`; retain the separate `main`
   ruleset unchanged.
4. Merge the workflow changes, then dispatch **Release addon** from `main`.
   Verify that the new version-bump PR runs the normal checks. After review and
   merge, verify that the main run tests the merge SHA and publishes the version
   tag, assets for each configured target, and catalog entries.
5. Remove obsolete release deploy keys and the
   `RELEASE_VERSION_DEPLOY_KEY` environment secret if still configured.

To revoke addon index writes, remove the App bypass, uninstall the App, revoke
its key, and delete the environment variable/secret. Keep main protection in
place. Failed publication can be retried from its original main workflow run;
existing tags are never moved.
