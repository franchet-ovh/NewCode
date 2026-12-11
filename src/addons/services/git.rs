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

fn git_state_exists(workspace: &Path, markers: &[&str]) -> Result<bool, String> {
    for marker in markers {
        let path = git(workspace, None, &["rev-parse", "--git-path", marker])?;
        match std::fs::symlink_metadata(workspace.join(path.trim_end_matches('\n'))) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(format!("Cannot inspect Git state ({marker}): {error}")),
        }
    }
    Ok(false)
}

fn publish_rebased(
    manifest: &Manifest,
    workspace: &Path,
    remote: &str,
    branch: &str,
    base: &str,
    conflict: &mut Option<focus_addon_sdk::AgentRebaseConflict>,
) -> Result<String, String> {
    let base_ref = format!("refs/heads/{base}");
    git(workspace, None, &["check-ref-format", &base_ref])?;
    valid_branch(workspace, None, branch)?;
    if git_state_exists(workspace, REBASE_STATE)?
        || git_state_exists(
            workspace,
            &[
                "MERGE_HEAD",
                "CHERRY_PICK_HEAD",
                "REVERT_HEAD",
                "sequencer",
                "BISECT_START",
            ],
        )?
        || !git(
            workspace,
            None,
            &[
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
        )?
        .trim()
        .is_empty()
    {
        return Err(
            "Publication requires a clean worktree with no Git operation in progress".into(),
        );
    }
    let url = remote_url(workspace, None, remote)?;
    let push_url = push_url(manifest, workspace, None, remote)?;
    // Fetch only the configured base and resolve the commit from this fetch.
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
            remote.into(),
            base_ref,
        ],
        &url,
    )
    .map_err(|error| format!("Could not fetch {remote}/{base}: {error}"))?;
    let base_commit = git(
        workspace,
        None,
        &["rev-parse", "--verify", "FETCH_HEAD^{commit}"],
    )?;
    let original_head = git(workspace, None, &["rev-parse", "HEAD"])?;
    if let Err(error) = git(
        workspace,
        None,
        &[
            "-c",
            "rebase.updateRefs=false",
            "rebase",
            "--no-autostash",
            base_commit.trim(),
        ],
    ) {
        let recovery = git_state_exists(workspace, REBASE_STATE).and_then(|in_progress| {
            if in_progress {
                let unmerged = git(workspace, None, &["ls-files", "--unmerged"]);
                git(workspace, None, &["rebase", "--abort"])?;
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
    if git(workspace, None, &["rev-list", "--count", &range])?.trim() == "0" {
        return Err("No commits remain above the PR base after rebase; no PR created".into());
    }
    authenticated_git(
        manifest,
        workspace,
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
    let perform = || -> Result<String, String> {
        let _lease = if operation.mutation() {
            Some(crate::repository_jobs::acquire(workspace)?)
        } else {
            None
        };
        if let Some(expected) = expected_branch {
            if git(workspace, runtime, &["symbolic-ref", "--short", "HEAD"])?.trim() != expected {
                return Err("Agent worktree branch changed; publication stopped".into());
            }
        }
        if operation.mutation()
            && let Some(expected) = fingerprint
        {
            if focus_addon_support::agent::worktree_fingerprint(workspace)? != expected {
                return Err("Agent worktree changed after validation; re-run coding/checks before publication".into());
            }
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
                valid_branch(workspace, runtime, &branch)?;
                if push_url(manifest, workspace, runtime, &remote)? != url {
                    return Err("Repair push destination changed; worktree retained".into());
                }
                let head = git(workspace, runtime, &["rev-parse", "HEAD"])?;
                let head = head.trim();
                if head == expected
                    || !matches!(expected.len(), 40 | 64)
                    || !expected.bytes().all(|byte| byte.is_ascii_hexdigit())
                    || git(
                        workspace,
                        runtime,
                        &[
                            "--no-replace-objects",
                            "merge-base",
                            "--is-ancestor",
                            &expected,
                            head,
                        ],
                    )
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
                authenticated_git(manifest, workspace, runtime, &args, &url)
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
                publish_rebased(manifest, workspace, &remote, &branch, &base, &mut conflict)
            }
            GitOperation::RemoveWorktree { expected } => {
                if expected_branch.is_none() || runtime.is_some() {
                    return Err("Only editor-owned host agent worktrees can be removed".into());
                }
                if git(workspace, None, &["rev-parse", "HEAD"])?.trim() != expected
                    || !git(workspace, None, &["status", "--porcelain"])?.is_empty()
                {
                    return Err("Worktree changed since merge; cleanup stopped".into());
                }
                let path = workspace.to_str().ok_or("Unsupported worktree path")?;
                git(workspace, None, &["worktree", "remove", "--", path])
            }
            GitOperation::Commit { message } => {
                if message.trim().is_empty() {
                    return Err("A commit message is required".into());
                }
                git(workspace, runtime, &["add", "--all", "--", "."])?;
                if git(workspace, runtime, &["status", "--porcelain"])?.is_empty()
                    && git(workspace, runtime, &["rev-parse", "--verify", "MERGE_HEAD"]).is_err()
                {
                    return Ok("No uncommitted changes".into());
                }
                git(workspace, runtime, &["commit", "-m", &message])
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
                run(
                    git_command(workspace, runtime, &args, None, None)?,
                    None,
                    None,
                )
                .result()
            }
            GitOperation::Fetch { remote, branch } | GitOperation::Push { remote, branch } => {
                valid_branch(workspace, runtime, &branch)?;
                let url = if pushing {
                    push_url(manifest, workspace, runtime, &remote)?
                } else {
                    remote_url(workspace, runtime, &remote)?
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
                authenticated_git(manifest, workspace, runtime, &args, &url)
            }
            GitOperation::Checkout { branch, remote } => {
                valid_branch(workspace, runtime, &branch)?;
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
                valid_branch(workspace, runtime, &branch)?;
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
                valid_branch(workspace, runtime, &branch)?;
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
mod publication_tests {
    use super::*;
    #[test]
    fn publication_rechecks_branch_and_validated_files_before_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path();
        let command = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(workspace)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        command(&["init", "-b", "job"]);
        command(&["config", "user.name", "Agent test"]);
        command(&["config", "user.email", "agent@example.test"]);
        std::fs::write(workspace.join("file"), "validated").unwrap();
        command(&["add", "."]);
        command(&["commit", "-m", "initial"]);
        let manifest = Manifest::default();
        let operation = GitOperation::PublishRebased {
            remote: "origin".into(),
            branch: "job".into(),
            base: "main".into(),
        };
        let reply = execute_for_branch(
            &manifest,
            workspace,
            None,
            operation.clone(),
            Some("other-branch"),
            None,
        );
        assert!(!reply.ok);
        assert!(reply.output.contains("branch changed"));
        let fingerprint = focus_addon_support::agent::worktree_fingerprint(workspace).unwrap();
        std::fs::write(workspace.join("file"), "changed after validation").unwrap();
        let reply = execute_for_branch(
            &manifest,
            workspace,
            None,
            operation,
            Some("job"),
            Some(&fingerprint),
        );
        assert!(!reply.ok);
        assert!(reply.output.contains("changed after validation"));
    }

    #[test]
    fn repair_push_requires_the_exact_remote_head_and_a_fast_forward() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let remote = temp.path().join("remote.git");
        std::fs::create_dir(&repo).unwrap();
        let command = |args: &[&str]| git(&repo, None, args).unwrap().trim().to_owned();
        command(&["init", "-b", "job"]);
        command(&["config", "user.name", "Agent test"]);
        command(&["config", "user.email", "agent@example.test"]);
        command(&["commit", "--allow-empty", "-m", "root"]);
        let root = command(&["rev-parse", "HEAD"]);
        command(&["commit", "--allow-empty", "-m", "PR"]);
        let original = command(&["rev-parse", "HEAD"]);
        let remote_path = remote.to_str().unwrap();
        command(&["clone", "--bare", ".", remote_path]);
        command(&["remote", "add", "origin", remote_path]);
        command(&["commit", "--allow-empty", "-m", "repair"]);
        let repaired = command(&["rev-parse", "HEAD"]);
        let fingerprint = focus_addon_support::agent::worktree_fingerprint(&repo).unwrap();
        let push = |expected: &str| {
            execute_for_branch(
                &Manifest::default(),
                &repo,
                None,
                GitOperation::PushRepair {
                    remote: "origin".into(),
                    branch: "job".into(),
                    expected: expected.into(),
                    url: remote_path.into(),
                },
                Some("job"),
                Some(&fingerprint),
            )
        };
        let remote_ref = "refs/heads/job";
        let remote_head = || git(&remote, None, &["rev-parse", remote_ref]).unwrap();
        git(&remote, None, &["update-ref", remote_ref, &root]).unwrap();
        assert!(!push(&original).ok);
        assert_eq!(remote_head().trim(), root);
        git(&remote, None, &["update-ref", "-d", remote_ref]).unwrap();
        assert!(!push(&original).ok);
        assert!(git(&remote, None, &["rev-parse", "--verify", remote_ref]).is_err());
        git(&remote, None, &["update-ref", remote_ref, &original]).unwrap();
        let reply = push(&original);
        assert!(reply.ok, "{}", reply.output);
        assert_eq!(remote_head().trim(), repaired);
        command(&["reset", "--hard", &original]);
        let reply = push(&repaired);
        assert!(!reply.ok && reply.output.contains("fast-forward"));
        assert_eq!(remote_head().trim(), repaired);
    }

    #[test]
    fn rebased_publication_handles_advanced_base_conflict_empty_range_and_push_rejection() {
        for scenario in ["success", "conflict", "empty", "rejection"] {
            let temp = tempfile::tempdir().unwrap();
            let workspace = temp.path();
            let remote = workspace.join("remote.git");
            let repo = workspace.join("repo");
            std::fs::create_dir(&repo).unwrap();
            let command = |args: &[&str]| git(&repo, None, args).unwrap().trim().to_owned();
            let write = |path, data| std::fs::write(repo.join(path), data).unwrap();
            let commit = |message| {
                command(&["add", "--all"]);
                command(&["commit", "-m", message]);
            };
            command(&["init", "-b", "main"]);
            command(&["config", "user.name", "Agent test"]);
            command(&["config", "user.email", "agent@example.test"]);
            write("base", "initial");
            commit("initial");
            command(&["switch", "-c", "job"]);
            match scenario {
                "conflict" => write("base", "job"),
                "empty" => write("base", "advanced"),
                _ => write("job-file", "agent change"),
            }
            commit("agent changes");
            let original = command(&["rev-parse", "HEAD"]);
            command(&["switch", "main"]);
            write("base", "advanced");
            commit("advance base");
            let base = command(&["rev-parse", "HEAD"]);
            let remote_path = remote.to_str().unwrap();
            command(&["clone", "--bare", ".", remote_path]);
            if scenario != "rejection" {
                git(&remote, None, &["update-ref", "-d", "refs/heads/job"]).unwrap();
            }
            command(&["remote", "add", "origin", remote_path]);
            let worktree = workspace.join("worktree");
            command(&["worktree", "add", worktree.to_str().unwrap(), "job"]);
            let fingerprint = focus_addon_support::agent::worktree_fingerprint(&worktree).unwrap();
            let command = |args: &[&str]| git(&worktree, None, args).unwrap().trim().to_owned();

            let reply = execute_for_branch(
                &Manifest::default(),
                &worktree,
                None,
                GitOperation::PublishRebased {
                    remote: "origin".into(),
                    branch: "job".into(),
                    base: "main".into(),
                },
                Some("job"),
                Some(&fingerprint),
            );
            assert_eq!(command(&["branch", "--show-current"]), "job");
            assert!(command(&["status", "--porcelain"]).is_empty());
            assert!(!git_state_exists(&worktree, REBASE_STATE).unwrap());
            let head = command(&["rev-parse", "HEAD"]);
            let pushed = git(&remote, None, &["rev-parse", "--verify", "refs/heads/job"]);
            match scenario {
                "success" => {
                    assert!(reply.ok, "{}", reply.output);
                    assert_eq!(command(&["rev-parse", "HEAD^"]), base);
                    assert_eq!(pushed.unwrap().trim(), head);
                }
                "conflict" => {
                    assert!(!reply.ok);
                    assert_eq!(reply.code, focus_addon_sdk::AGENT_REBASE_CONFLICT);
                    let conflict: focus_addon_sdk::AgentRebaseConflict =
                        serde_json::from_str(&reply.output).unwrap();
                    assert_eq!(conflict.original_head, original);
                    assert_eq!(conflict.base_commit, base);
                    assert_eq!(head, original);
                    assert_eq!(
                        std::fs::read_to_string(worktree.join("base")).unwrap(),
                        "job"
                    );
                    assert!(pushed.is_err());
                }
                "empty" => {
                    assert!(
                        !reply.ok && reply.output.contains("No commits remain"),
                        "{}",
                        reply.output
                    );
                    assert_eq!(head, base);
                    assert!(pushed.is_err());
                }
                "rejection" => {
                    assert!(
                        !reply.ok && reply.output.contains("Could not push"),
                        "{}",
                        reply.output
                    );
                    assert_eq!(command(&["rev-parse", "HEAD^"]), base);
                    assert_eq!(pushed.unwrap().trim(), original);
                }
                _ => unreachable!(),
            }
        }
    }
}

#[cfg(test)]
mod worktree_cleanup_tests {
    use super::*;
    #[test]
    fn cleanup_preserves_edits_and_head_changes_then_removes_only_the_owned_worktree() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let command = |directory: &Path, args: &[&str]| {
            let output = Command::new("git")
                .current_dir(directory)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        command(&repo, &["init", "-b", "main"]);
        command(&repo, &["config", "user.name", "Agent test"]);
        command(&repo, &["config", "user.email", "agent@example.test"]);
        std::fs::write(repo.join("file"), "base").unwrap();
        command(&repo, &["add", "."]);
        command(&repo, &["commit", "-m", "initial"]);
        let worktree = root.path().join("worktree");
        command(
            &repo,
            &["worktree", "add", "-b", "job", worktree.to_str().unwrap()],
        );
        let expected = command(&worktree, &["rev-parse", "HEAD"]);
        let fingerprint = focus_addon_support::agent::worktree_fingerprint(&worktree).unwrap();
        let manifest = Manifest::default();
        let remove = |expected| {
            execute_for_branch(
                &manifest,
                &worktree,
                None,
                GitOperation::RemoveWorktree { expected },
                Some("job"),
                Some(&fingerprint),
            )
        };
        std::fs::write(worktree.join("file"), "keep these edits").unwrap();
        assert!(!remove(expected.clone()).ok);
        std::fs::write(worktree.join("file"), "base").unwrap();
        assert!(!remove("changed-head".into()).ok);
        assert!(worktree.exists());
        let reply = remove(expected);
        assert!(reply.ok, "{}", reply.output);
        assert!(!worktree.exists());
        assert_eq!(command(&repo, &["branch", "--show-current"]), "main");
        assert_eq!(std::fs::read_to_string(repo.join("file")).unwrap(), "base");
    }
}
