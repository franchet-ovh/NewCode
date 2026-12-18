use super::*;

fn git_command(
    workspace: &Path,
    runtime: Option<&Runtime>,
    args: &[String],
    auth: Option<(&str, &str)>,
    url: Option<&str>,
) -> Result<Command, String> {
    let mut env = vec![("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned())];
    if let (Some((user, secret)), Some(url)) = (auth, url) {
        let parsed = reqwest::Url::parse(url).map_err(|_| "Invalid Git remote")?;
        if parsed.scheme() == "https" && parsed.username().is_empty() {
            let auth = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{secret}"));
            env.extend([
                (
                    "GIT_CONFIG_COUNT".into(),
                    if user == "oauth2" { "4" } else { "1" }.into(),
                ),
                ("GIT_CONFIG_KEY_0".into(), format!("http.{url}.extraHeader")),
                (
                    "GIT_CONFIG_VALUE_0".into(),
                    format!("Authorization: Basic {auth}"),
                ),
            ]);
            if user == "oauth2" {
                // Repository hooks and helpers must not inherit the host's GitLab token.
                env.extend([
                    ("GIT_CONFIG_KEY_1".into(), "http.followRedirects".into()),
                    ("GIT_CONFIG_VALUE_1".into(), "false".into()),
                    ("GIT_CONFIG_KEY_2".into(), "core.hooksPath".into()),
                    ("GIT_CONFIG_VALUE_2".into(), "/dev/null".into()),
                    ("GIT_CONFIG_KEY_3".into(), "credential.helper".into()),
                    ("GIT_CONFIG_VALUE_3".into(), String::new()),
                ]);
            }
        }
    }
    let trace_variables = [
        "GIT_TRACE",
        "GIT_TRACE_CURL",
        "GIT_CURL_VERBOSE",
        "GIT_TRACE_PACKET",
        "GIT_TRACE2",
        "GIT_TRACE2_EVENT",
        "GIT_TRACE2_PERF",
    ];
    let mut command = if let Some(runtime) = runtime {
        let mut command = runtime.command_with_env("env", &env);
        for key in trace_variables {
            command.arg("-u").arg(key);
        }
        command
            .arg("git")
            .arg("-C")
            .arg(runtime.container_path(workspace)?);
        command
    } else {
        let mut command = Command::new("git");
        command.current_dir(workspace);
        for (key, value) in &env {
            command.env(key, value);
        }
        command
    };
    for key in trace_variables {
        command.env_remove(key);
    }
    command.args(args);
    Ok(command)
}
fn git(workspace: &Path, runtime: Option<&Runtime>, args: &[&str]) -> Result<String, String> {
    let args: Vec<_> = args.iter().map(|s| s.to_string()).collect();
    run(
        git_command(workspace, runtime, &args, None, None)?,
        None,
        None,
    )
    .result()
}
fn valid_branch(workspace: &Path, runtime: Option<&Runtime>, branch: &str) -> Result<(), String> {
    if branch.starts_with('-') || branch == "HEAD" {
        return Err("Choose a valid branch name".into());
    }
    git(
        workspace,
        runtime,
        &["check-ref-format", "--branch", branch],
    )
    .map(|_| ())
}
fn remote_url(workspace: &Path, runtime: Option<&Runtime>, remote: &str) -> Result<String, String> {
    if !git(workspace, runtime, &["remote"])?
        .lines()
        .any(|name| name == remote)
    {
        return Err("Choose a configured Git remote".into());
    }
    git(workspace, runtime, &["remote", "get-url", remote]).map(|s| s.trim().to_owned())
}
fn push_url(
    manifest: &Manifest,
    workspace: &Path,
    runtime: Option<&Runtime>,
    remote: &str,
) -> Result<String, String> {
    remote_url(workspace, runtime, remote)?;
    let args = if manifest.id == "gitlab" {
        vec!["remote", "get-url", "--push", "--all", remote]
    } else {
        vec!["remote", "get-url", "--push", remote]
    };
    let urls = git(workspace, runtime, &args)?;
    if urls.lines().count() != 1 {
        return Err("Select a remote with a single push destination".into());
    }
    Ok(urls.trim().into())
}
fn git_token(manifest: &Manifest, url: &str) -> Option<String> {
    let expected = reqwest::Url::parse(&if manifest.id == "gitlab" {
        credential_origin(manifest).ok()?
    } else {
        manifest.credential.as_ref()?.git_origin.clone()?
    })
    .ok()?;
    let actual = reqwest::Url::parse(url).ok()?;
    (actual.scheme() == "https"
        && actual.origin() == expected.origin()
        && actual.username().is_empty()
        && actual.password().is_none())
    .then(|| token(manifest))
    .flatten()
}

fn git_auth<'a>(manifest: &Manifest, secret: Option<&'a str>) -> Option<(&'static str, &'a str)> {
    let user = if manifest.id == "gitlab" {
        "oauth2"
    } else {
        "x-access-token"
    };
    secret.map(|secret| (user, secret))
}

fn authenticated_git(
    manifest: &Manifest,
    workspace: &Path,
    runtime: Option<&Runtime>,
    args: &[String],
    url: &str,
) -> Result<String, String> {
    let secret = git_token(manifest, url);
    run(
        git_command(
            workspace,
            runtime,
            args,
            git_auth(manifest, secret.as_deref()),
            Some(url),
        )?,
        None,
        secret.as_deref(),
    )
    .result()
}

const REBASE_STATE: &[&str] = &["rebase-merge", "rebase-apply"];

struct PublicationWorktree<'a> {
    path: &'a Path,
    runtime: Option<&'a Runtime>,
    repository: &'a Path,
}

impl PublicationWorktree<'_> {
    fn git(&self, args: &[&str]) -> Result<String, String> {
        let Some(runtime) = self.runtime else {
            return git(self.path, None, args);
        };
        let mut command =
            focus_addon_support::agent::worktree_git_command(self.path, Some(runtime));
        command.args(args);
        run(command, None, None).result()
    }

    fn git_state_exists(&self, markers: &[&str]) -> Result<bool, String> {
        for marker in markers {
            let path = self.git(&["rev-parse", "--git-path", marker])?;
            if focus_addon_support::agent::worktree_git_marker(
                self.path,
                self.runtime,
                Path::new(path.trim_end_matches('\n')),
            )? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

struct LeasedHead<'a> {
    expected: &'a str,
    url: &'a str,
    before_merge: bool,
    new_review: bool,
}

fn publish_branch(
    manifest: &Manifest,
    worktree: &PublicationWorktree<'_>,
    remote: &str,
    branch: &str,
    base: &str,
    lease: Option<LeasedHead<'_>>,
    conflict: &mut Option<focus_addon_sdk::AgentRebaseConflict>,
) -> Result<String, String> {
    let base_ref = format!("refs/heads/{base}");
    worktree.git(&["check-ref-format", &base_ref])?;
    valid_branch(worktree.repository, None, branch)?;
    if worktree.git_state_exists(REBASE_STATE)?
        || worktree.git_state_exists(&[
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "sequencer",
            "BISECT_START",
        ])?
        || !worktree
            .git(&[
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ])?
            .trim()
            .is_empty()
    {
        return Err(
            "Publication requires a clean worktree with no Git operation in progress".into(),
        );
    }
    let url = remote_url(worktree.repository, None, remote)?;
    let push_url = push_url(manifest, worktree.repository, None, remote)?;
    if let Some(lease) = &lease
        && (lease.url != push_url || !lease.new_review && !valid_oid(lease.expected))
    {
        return Err("PR push destination or expected head is invalid".into());
    }
    let original_head = worktree.git(&["rev-parse", "HEAD"])?;
    let base_commit = fetch_commit(
        manifest,
        worktree.repository,
        if lease.is_some() { &push_url } else { remote },
        if lease.is_some() { &push_url } else { &url },
        &base_ref,
    )
    .map_err(|error| format!("Could not fetch {remote}/{base}: {error}"))?;
    let mut args = vec!["-c", "rebase.updateRefs=false", "rebase", "--no-autostash"];
    if let Some(lease) = &lease
        && !lease.new_review
    {
        if lease.before_merge {
            if original_head.trim() != lease.expected {
                return Err("Local branch no longer matches the tracked PR head".into());
            }
            if worktree
                .git(&[
                    "merge-base",
                    "--is-ancestor",
                    base_commit.trim(),
                    lease.expected,
                ])
                .is_ok()
            {
                return Ok(String::new());
            }
        } else if worktree
            .git(&["merge-base", "--is-ancestor", lease.expected, "HEAD"])
            .is_ok()
            && worktree
                .git(&[
                    "diff-tree",
                    "--quiet",
                    &format!("{}^", lease.expected),
                    lease.expected,
                ])
                .is_ok()
        {
            // The starter is deliberately empty. Force replay even when the base is unchanged.
            args.extend(["--no-keep-empty", "--force-rebase"]);
        }
    }
    args.push(base_commit.trim());
    if let Err(error) = worktree.git(&args) {
        let recovery = worktree
            .git_state_exists(REBASE_STATE)
            .and_then(|in_progress| {
                if in_progress {
                    let unmerged = worktree.git(&["ls-files", "--unmerged"]);
                    worktree.git(&["rebase", "--abort"])?;
                    if unmerged.is_ok_and(|files| !files.is_empty()) {
                        *conflict = Some(focus_addon_sdk::AgentRebaseConflict {
                            original_head: original_head.trim().into(),
                            base_commit: base_commit.trim().into(),
                        });
                    }
                }
                Ok(())
            });
        let error = format!("Could not rebase onto {remote}/{base}: {error}");
        return Err(match recovery {
            Ok(()) => error,
            Err(abort_error) => {
                format!("{error}\nCould not confirm or abort the rebase: {abort_error}")
            }
        });
    }
    let range = format!("{}..HEAD", base_commit.trim());
    let empty = if lease.is_some() {
        worktree.git(&["rev-parse", "HEAD^{tree}"])?
            == worktree.git(&["rev-parse", &format!("{}^{{tree}}", base_commit.trim())])?
    } else {
        worktree.git(&["rev-list", "--count", &range])?.trim() == "0"
    };
    if empty {
        if lease.is_some() {
            worktree.git(&["reset", "--keep", original_head.trim()])?;
            return Err("No commits remain above the PR base after rebase; draft retained".into());
        }
        return Err("No commits remain above the PR base after rebase; no PR created".into());
    }
    if let Some(lease) = lease {
        let head = worktree.git(&["rev-parse", "HEAD"])?;
        if lease.new_review {
            return Ok(head.trim().into());
        }
        if let Err(error) = push_leased(
            manifest,
            worktree.repository,
            lease.url,
            branch,
            lease.expected,
            head.trim(),
        ) {
            let reference = format!("refs/heads/{branch}");
            let remote = authenticated_git(
                manifest,
                worktree.repository,
                None,
                &[
                    "ls-remote".into(),
                    "--refs".into(),
                    "--".into(),
                    lease.url.into(),
                    reference.clone(),
                ],
                lease.url,
            );
            match remote {
                Ok(remote) if remote.trim() == format!("{}\t{reference}", head.trim()) => (),
                Ok(_) => {
                    worktree.git(&["reset", "--keep", original_head.trim()])?;
                    return Err(format!(
                        "Could not push {branch} with its PR head lease: {error}"
                    ));
                }
                Err(_) => return Err(format!("Could not confirm the push to {branch}: {error}")),
            }
        }
        return Ok(head.trim().into());
    }
    authenticated_git(
        manifest,
        worktree.repository,
        None,
        &[
            "push".into(),
            "--set-upstream".into(),
            "--no-follow-tags".into(),
            "--".into(),
            remote.into(),
            format!("refs/heads/{branch}:refs/heads/{branch}"),
        ],
        &push_url,
    )
    .map_err(|error| format!("Could not push {branch} to {remote} after rebase: {error}"))
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn fetch_commit(
    manifest: &Manifest,
    workspace: &Path,
    source: &str,
    url: &str,
    reference: &str,
) -> Result<String, String> {
    authenticated_git(
        manifest,
        workspace,
        None,
        &[
            "fetch".into(),
            "--no-tags".into(),
            "--no-prune".into(),
            "--no-recurse-submodules".into(),
            "--refmap=".into(),
            "--".into(),
            source.into(),
            reference.into(),
        ],
        url,
    )?;
    git(
        workspace,
        None,
        &["rev-parse", "--verify", "FETCH_HEAD^{commit}"],
    )
}

fn push_leased(
    manifest: &Manifest,
    workspace: &Path,
    url: &str,
    branch: &str,
    expected: &str,
    head: &str,
) -> Result<String, String> {
    let reference = format!("refs/heads/{branch}");
    authenticated_git(
        manifest,
        workspace,
        None,
        &[
            "push".into(),
            format!("--force-with-lease={reference}:{expected}"),
            "--no-follow-tags".into(),
            "--recurse-submodules=no".into(),
            "--".into(),
            url.into(),
            format!("{head}:{reference}"),
        ],
        url,
    )
}

pub(super) fn execute(
    manifest: &Manifest,
    workspace: &Path,
    runtime: Option<&Runtime>,
    operation: GitOperation,
) -> ServiceReply {
    execute_for_branch(manifest, workspace, runtime, operation, None, None)
}
pub(in crate::addons) fn execute_for_branch(
    manifest: &Manifest,
    workspace: &Path,
    runtime: Option<&Runtime>,
    operation: GitOperation,
    expected_branch: Option<&str>,
    fingerprint: Option<&str>,
) -> ServiceReply {
    execute_scoped(
        manifest,
        workspace,
        runtime,
        operation,
        expected_branch,
        fingerprint,
        None,
    )
}

pub(in crate::addons) fn execute_container_agent(
    manifest: &Manifest,
    path: &Path,
    runtime: &Runtime,
    operation: GitOperation,
    branch: &str,
    fingerprint: Option<&str>,
) -> ServiceReply {
    execute_scoped(
        manifest,
        path,
        None,
        operation,
        Some(branch),
        fingerprint,
        Some(runtime),
    )
}

fn execute_scoped(
    manifest: &Manifest,
    workspace: &Path,
    runtime: Option<&Runtime>,
    operation: GitOperation,
    expected_branch: Option<&str>,
    fingerprint: Option<&str>,
    agent_runtime: Option<&Runtime>,
) -> ServiceReply {
    let repository = agent_runtime.map_or(workspace, |runtime| runtime.host_workspace.as_path());
    let worktree = PublicationWorktree {
        path: workspace,
        runtime: agent_runtime,
        repository,
    };
    let mut conflict = None;
    let runtime = if manifest.id == "gitlab"
        && match &operation {
            GitOperation::Read { args } => args.first().is_some_and(|arg| arg == "remote"),
            GitOperation::Fetch { .. }
            | GitOperation::Push { .. }
            | GitOperation::DeleteRemote { .. } => true,
            _ => false,
        } {
        None
    } else {
        runtime
    };
    let local_git = |args: &[&str]| {
        if agent_runtime.is_some() {
            worktree.git(args)
        } else {
            git(workspace, runtime, args)
        }
    };
    let perform = || -> Result<String, String> {
        let _lease = if operation.mutation() {
            Some(crate::repository_jobs::acquire(repository)?)
        } else {
            None
        };
        if let Some(runtime) = agent_runtime {
            if !focus_addon_support::agent::container_worktree_exists(runtime, workspace, false)? {
                return Err("The Dev Container agent worktree is missing".into());
            }
            let common = git(
                repository,
                None,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let expected = runtime.container_path(Path::new(common.trim_end_matches('\n')))?;
            let actual = local_git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
            let top = local_git(&["rev-parse", "--show-toplevel"])?;
            if Path::new(actual.trim_end_matches('\n')) != expected
                || Path::new(top.trim_end_matches('\n')) != workspace
            {
                return Err("The agent worktree no longer belongs to the shared repository".into());
            }
        }
        if let Some(expected) = expected_branch
            && local_git(&["symbolic-ref", "--short", "HEAD"])?.trim() != expected
        {
            return Err("Agent worktree branch changed; publication stopped".into());
        }
        if operation.mutation()
            && let Some(expected) = fingerprint
            && focus_addon_support::agent::fingerprint(workspace, agent_runtime)? != expected
        {
            return Err(
                "Agent worktree changed after validation; re-run coding/checks before publication"
                    .into(),
            );
        }
        let pushing = matches!(&operation, GitOperation::Push { .. });
        match operation {
            GitOperation::PushRepair {
                remote,
                branch,
                expected,
                url,
            } => {
                if expected_branch != Some(branch.as_str()) || fingerprint.is_none() {
                    return Err("Repair publication requires a validated agent worktree".into());
                }
                valid_branch(repository, runtime, &branch)?;
                if push_url(manifest, repository, runtime, &remote)? != url {
                    return Err("Repair push destination changed; worktree retained".into());
                }
                let head = local_git(&["rev-parse", "HEAD"])?;
                let head = head.trim();
                if head == expected
                    || !matches!(expected.len(), 40 | 64)
                    || !expected.bytes().all(|byte| byte.is_ascii_hexdigit())
                    || local_git(&[
                        "--no-replace-objects",
                        "merge-base",
                        "--is-ancestor",
                        &expected,
                        head,
                    ])
                    .is_err()
                {
                    return Err("Repair must advance the original PR head by fast-forward".into());
                }
                // Compare the old ref atomically. The pinned source above is a strict
                // descendant, so the lease cannot authorize a non-fast-forward update.
                let reference = format!("refs/heads/{branch}");
                let args = vec![
                    "push".into(),
                    format!("--force-with-lease={reference}:{expected}"),
                    "--no-follow-tags".into(),
                    "--recurse-submodules=no".into(),
                    "--".into(),
                    url.clone(),
                    format!("{head}:{reference}"),
                ];
                authenticated_git(manifest, repository, runtime, &args, &url)
            }
            GitOperation::PushDraftStarter {
                remote,
                branch,
                base,
                message,
                url,
            } => {
                if manifest.id != "github" || expected_branch.is_some() || branch == base {
                    return Err("Invalid draft starter request".into());
                }
                valid_branch(workspace, None, &branch)?;
                valid_branch(workspace, None, &base)?;
                if push_url(manifest, workspace, None, &remote)? != url {
                    return Err("Draft push destination changed".into());
                }
                let base = fetch_commit(
                    manifest,
                    workspace,
                    &url,
                    &url,
                    &format!("refs/heads/{base}"),
                )?;
                let parent = base.trim();
                let tree = format!("{parent}^{{tree}}");
                let head = git(
                    workspace,
                    None,
                    &["commit-tree", &tree, "-p", parent, "-m", &message],
                )?;
                push_leased(manifest, workspace, &url, &branch, "", head.trim())?;
                Ok(head.trim().into())
            }
            GitOperation::PublishLeased {
                remote,
                branch,
                base,
                expected,
                url,
                before_merge,
            } => {
                if manifest.id != "github"
                    || expected_branch != Some(branch.as_str())
                    || fingerprint.is_none()
                    || runtime.is_some()
                    || branch == base
                {
                    return Err("Leased rebase requires a validated GitHub agent worktree".into());
                }
                publish_branch(
                    manifest,
                    &worktree,
                    &remote,
                    &branch,
                    &base,
                    Some(LeasedHead {
                        expected: &expected,
                        url: &url,
                        before_merge,
                        new_review: false,
                    }),
                    &mut conflict,
                )
            }
            GitOperation::PublishLocalReview {
                remote,
                branch,
                base,
                url,
                expected,
            } => {
                if !matches!(manifest.id.as_str(), "github" | "gitlab")
                    || expected_branch != Some(branch.as_str())
                    || fingerprint.is_none()
                    || runtime.is_some()
                    || branch == base
                    || url != push_url(manifest, repository, None, &remote)?
                {
                    return Err("Local issue review requires a validated agent worktree and recorded destination".into());
                }
                if let Some(expected) = expected {
                    let head = local_git(&["rev-parse", "HEAD"])?;
                    if head.trim() != expected
                        || !valid_oid(&expected)
                        || !local_git(&["status", "--porcelain", "--untracked-files=all"])?
                            .trim()
                            .is_empty()
                    {
                        return Err("The branch changed after review preparation".into());
                    }
                    let reference = format!("refs/heads/{branch}");
                    let remote_head = authenticated_git(
                        manifest,
                        repository,
                        None,
                        &[
                            "ls-remote".into(),
                            "--refs".into(),
                            "--".into(),
                            url.clone(),
                            reference.clone(),
                        ],
                        &url,
                    )?;
                    if remote_head.trim() == format!("{expected}\t{reference}") {
                        return Ok(expected);
                    }
                    if !remote_head.trim().is_empty() {
                        return Err(
                            "The remote branch has a different head; publication stopped".into(),
                        );
                    }
                    push_leased(manifest, repository, &url, &branch, "", &expected)?;
                    return Ok(expected);
                }
                publish_branch(
                    manifest,
                    &worktree,
                    &remote,
                    &branch,
                    &base,
                    Some(LeasedHead {
                        expected: "",
                        url: &url,
                        before_merge: false,
                        new_review: true,
                    }),
                    &mut conflict,
                )
            }
            GitOperation::PublishRebased {
                remote,
                branch,
                base,
            } => {
                if expected_branch != Some(branch.as_str())
                    || fingerprint.is_none()
                    || runtime.is_some()
                {
                    return Err("Rebased publication requires a validated agent worktree".into());
                }
                // Keep the push under this lease because rebasing can change the fingerprint.
                publish_branch(
                    manifest,
                    &worktree,
                    &remote,
                    &branch,
                    &base,
                    None,
                    &mut conflict,
                )
            }
            GitOperation::RemoveWorktree { expected } => {
                if expected_branch.is_none() || runtime.is_some() {
                    return Err("Only editor-owned agent worktrees can be removed".into());
                }
                if local_git(&["rev-parse", "HEAD"])?.trim() != expected
                    || !local_git(&["status", "--porcelain"])?.is_empty()
                {
                    return Err("Worktree changed since merge; cleanup stopped".into());
                }
                if let Some(runtime) = agent_runtime {
                    return focus_addon_support::agent::remove_container_worktree(
                        runtime, workspace, false,
                    );
                }
                let path = workspace.to_str().ok_or("Unsupported worktree path")?;
                git(workspace, None, &["worktree", "remove", "--", path])
            }
            GitOperation::Commit { message } => {
                if message.trim().is_empty() {
                    return Err("A commit message is required".into());
                }
                local_git(&["add", "--all", "--", "."])?;
                if local_git(&["status", "--porcelain"])?.is_empty()
                    && local_git(&["rev-parse", "--verify", "MERGE_HEAD"]).is_err()
                {
                    return Ok("No uncommitted changes".into());
                }
                local_git(&["commit", "-m", &message])
            }
            GitOperation::Read { args } => {
                let allowed = matches!(
                    args.first().map(String::as_str),
                    Some(
                        "rev-list"
                            | "rev-parse"
                            | "remote"
                            | "log"
                            | "status"
                            | "show-ref"
                            | "symbolic-ref"
                            | "worktree"
                            | "check-ref-format"
                    )
                );
                if !allowed {
                    return Err("Unsupported Git read operation".into());
                }
                // Avoid read commands' mutation flags (e.g. `remote set-url`, `worktree remove`).
                if args.first().is_some_and(|s| s == "remote")
                    && args.len() > 1
                    && args.get(1).map(String::as_str) != Some("get-url")
                {
                    return Err("Only remote listing/get-url is supported".into());
                }
                if args.first().is_some_and(|s| s == "worktree")
                    && args.get(1).map(String::as_str) != Some("list")
                {
                    return Err("Only worktree listing is supported".into());
                }
                if args.first().is_some_and(|s| s == "symbolic-ref")
                    && args != ["symbolic-ref", "--short", "HEAD"]
                {
                    return Err("Only current-branch queries are supported".into());
                }
                local_git(&args.iter().map(String::as_str).collect::<Vec<_>>())
            }
            GitOperation::Fetch { remote, branch } | GitOperation::Push { remote, branch } => {
                valid_branch(repository, runtime, &branch)?;
                let url = if pushing {
                    push_url(manifest, repository, runtime, &remote)?
                } else {
                    remote_url(repository, runtime, &remote)?
                };
                let args = if pushing {
                    vec![
                        "push".into(),
                        "--set-upstream".into(),
                        "--".into(),
                        remote,
                        branch,
                    ]
                } else {
                    vec![
                        "fetch".into(),
                        "--".into(),
                        remote.clone(),
                        format!("refs/heads/{branch}:refs/remotes/{remote}/{branch}"),
                    ]
                };
                authenticated_git(manifest, repository, runtime, &args, &url)
            }
            GitOperation::Checkout { branch, remote } => {
                valid_branch(repository, runtime, &branch)?;
                remote_url(workspace, runtime, &remote)?;
                if !git(workspace, runtime, &["status", "--porcelain"])?
                    .trim()
                    .is_empty()
                {
                    return Err(
                        "Save and commit or stash worktree changes before switching branches"
                            .into(),
                    );
                }
                if git(
                    workspace,
                    runtime,
                    &["show-ref", "--verify", &format!("refs/heads/{branch}")],
                )
                .is_ok()
                {
                    git(workspace, runtime, &["switch", &branch])
                } else {
                    git(
                        workspace,
                        runtime,
                        &[
                            "switch",
                            "--track",
                            "-c",
                            &branch,
                            &format!("{remote}/{branch}"),
                        ],
                    )
                }
            }
            GitOperation::DeleteLocal {
                branch,
                expected,
                base,
            } => {
                valid_branch(repository, runtime, &branch)?;
                valid_branch(workspace, runtime, &base)?;
                if branch == base {
                    return Err("The base branch cannot be deleted".into());
                }
                let reference = format!("refs/heads/{branch}");
                if git(workspace, runtime, &["rev-parse", "--verify", &reference])?.trim()
                    != expected
                {
                    return Err("Local branch contains different commits; kept it".into());
                }
                let current = git(workspace, runtime, &["symbolic-ref", "--short", "HEAD"])
                    .unwrap_or_default();
                if current.trim() == branch {
                    if !git(workspace, runtime, &["status", "--porcelain"])?
                        .trim()
                        .is_empty()
                    {
                        return Err("Worktree has changes; branch cleanup is pending".into());
                    }
                    git(workspace, runtime, &["switch", &base])?;
                }
                let worktrees = git(workspace, runtime, &["worktree", "list", "--porcelain"])?;
                if worktrees
                    .lines()
                    .any(|line| line == format!("branch {reference}"))
                {
                    return Err("Branch is checked out in another worktree; kept it".into());
                }
                git(
                    workspace,
                    runtime,
                    &["update-ref", "-d", &reference, &expected],
                )
            }
            GitOperation::DeleteRemote {
                remote,
                branch,
                expected,
            } => {
                valid_branch(repository, runtime, &branch)?;
                let url = push_url(manifest, workspace, runtime, &remote)?;
                let args = vec![
                    "push".into(),
                    format!("--force-with-lease=refs/heads/{branch}:{expected}"),
                    "--".into(),
                    remote,
                    format!(":refs/heads/{branch}"),
                ];
                let secret = git_token(manifest, &url);
                run(
                    git_command(
                        workspace,
                        runtime,
                        &args,
                        git_auth(manifest, secret.as_deref()),
                        Some(&url),
                    )?,
                    None,
                    secret.as_deref(),
                )
                .result()
            }
        }
    };
    let result = perform();
    if let Some(conflict) = conflict
        && let Ok(output) = serde_json::to_string(&conflict)
    {
        return ServiceReply::error(focus_addon_sdk::AGENT_REBASE_CONFLICT, output);
    }
    result
        .map(ServiceReply::success)
        .unwrap_or_else(|e| ServiceReply::error("git", e))
}

/// Cancellable native fetch for background worktree preparation.
pub(in crate::addons) fn fetch_agent(
    manifest: &Manifest,
    workspace: &Path,
    remote: &str,
    branch: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    let _lease = crate::repository_jobs::acquire(workspace)?;
    valid_branch(workspace, None, branch)?;
    let url = remote_url(workspace, None, remote)?;
    let secret = git_token(manifest, &url);
    let args = vec![
        "fetch".into(),
        "--".into(),
        remote.into(),
        format!("refs/heads/{branch}:refs/remotes/{remote}/{branch}"),
    ];
    super::run_cancelled(
        git_command(
            workspace,
            None,
            &args,
            git_auth(manifest, secret.as_deref()),
            Some(&url),
        )?,
        None,
        secret.as_deref(),
        Some(cancel),
    )
    .result()
    .map(|_| ())
}

#[cfg(test)]
mod publication_tests;

#[cfg(test)]
mod worktree_cleanup_tests;
