//! Git command execution, status parsing, snapshots, and conflict classification.

use super::{
    model::ExplorerDecoration,
    stats::{self, LineStats},
    worktree::Stash,
};
use crate::dev_container::Runtime;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(test)]
pub(super) use status_tests::{git, snapshot};

pub(super) fn git_with(
    root: &Path,
    args: &[&str],
    runtime: Option<&Runtime>,
) -> Result<Vec<u8>, String> {
    git_with_env(root, args, runtime, &[])
}

pub(super) fn git_with_env(
    root: &Path,
    args: &[&str],
    runtime: Option<&Runtime>,
    environment: &[(String, String)],
) -> Result<Vec<u8>, String> {
    let mut command = if let Some(runtime) = runtime {
        let remote_root = runtime.container_path(root)?;
        let mut command = runtime.command_with_env("git", environment);
        command.arg("-C").arg(remote_root);
        command
    } else {
        let mut command = Command::new("git");
        command
            .current_dir(root)
            .envs(environment.iter().map(|(key, value)| (key, value)));
        command
    };
    let output = command
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("--literal-pathspecs")
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        Err([stderr.trim(), stdout.trim()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Change {
    pub(super) path: String,
    pub(super) old: Option<String>,
    pub(super) index: char,
    pub(super) work: char,
    pub(super) worktree_file: bool,
}

pub(super) fn changes(bytes: &[u8]) -> impl Iterator<Item = (Change, &[u8])> {
    let mut fields = bytes.split(|b| *b == 0).filter(|s| !s.is_empty());
    std::iter::from_fn(move || {
        let field = fields.find(|field| field.len() >= 4)?;
        let index = field[0] as char;
        let work = field[1] as char;
        let old = if matches!(index, 'R' | 'C') || matches!(work, 'R' | 'C') {
            fields
                .next()
                .map(|s| String::from_utf8_lossy(s).into_owned())
        } else {
            None
        };
        let path = &field[3..];
        let change = Change {
            path: String::from_utf8_lossy(path).into_owned(),
            old,
            index,
            work,
            worktree_file: false,
        };
        Some((change, path))
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Tracking {
    pub upstream: Option<String>,
    pub ahead: u64,
    pub behind: u64,
    pub counts_known: bool,
    pub detached: bool,
    pub unborn: bool,
}

fn branch_status(bytes: &[u8]) -> (String, Tracking) {
    let text = String::from_utf8_lossy(bytes);
    let mut branch = String::new();
    let mut oid = String::new();
    let mut tracking = Tracking::default();
    for field in text.split('\0') {
        if let Some(value) = field.strip_prefix("# branch.head ") {
            tracking.detached = value == "(detached)";
            branch = value.to_owned();
        } else if let Some(value) = field.strip_prefix("# branch.oid ") {
            tracking.unborn = value == "(initial)";
            oid = value.to_owned();
        } else if let Some(value) = field.strip_prefix("# branch.upstream ") {
            tracking.upstream = Some(value.to_owned());
        } else if let Some(value) = field.strip_prefix("# branch.ab ") {
            tracking.counts_known = true;
            for count in value.split_whitespace() {
                if let Some(value) = count.strip_prefix('+') {
                    tracking.ahead = value.parse().unwrap_or(0);
                } else if let Some(value) = count.strip_prefix('-') {
                    tracking.behind = value.parse().unwrap_or(0);
                }
            }
        }
    }
    if tracking.detached {
        branch = format!("Detached HEAD ({})", &oid[..oid.len().min(8)]);
    }
    (branch, tracking)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub(super) root: PathBuf,
    pub(super) branch: String,
    pub(super) tracking: Tracking,
    pub(super) stash: Option<Stash>,
    pub(super) files: Vec<Change>,
    pub(super) counts: [HashMap<String, LineStats>; 2],
    pub(super) explorer: HashMap<PathBuf, ExplorerDecoration>,
}

pub(super) fn snapshot_with(
    workspace: &Path,
    runtime: Option<&Runtime>,
) -> Result<Snapshot, String> {
    let root = git_with(workspace, &["rev-parse", "--show-toplevel"], runtime)?;
    let root = PathBuf::from(String::from_utf8_lossy(&root).trim_end());
    let root = runtime.map_or(Ok(root.clone()), |runtime| runtime.host_path(&root))?;
    snapshot_at(root, workspace, runtime, None)
}

/// Restrict working-tree access to known changes; an empty scope matches no paths.
pub(super) fn snapshot_at(
    root: PathBuf,
    workspace: &Path,
    runtime: Option<&Runtime>,
    paths: Option<&[String]>,
) -> Result<Snapshot, String> {
    let scope = |mut args: Vec<&str>| -> Vec<String> {
        args.push("--");
        let mut args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        if let Some(paths) = paths {
            if paths.is_empty() {
                // Literal pathspec, guaranteed absent because Git cannot track .git.
                args.push(".git/focus-empty-scope".into());
            } else {
                args.extend(paths.iter().cloned());
            }
        }
        args
    };
    let run = |args: Vec<String>| {
        git_with(
            &root,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            runtime,
        )
    };
    let tracked_status = run(scope(vec![
        "status",
        "--porcelain=v2",
        "--branch",
        "-z",
        "--untracked-files=no",
    ]))?;
    let (branch, tracking) = branch_status(&tracked_status);
    // Ordinary tracked records include the HEAD and index modes. Exclude
    // submodules and paths absent in HEAD from the worktree actions.
    let tracked_files: HashSet<_> = tracked_status
        .split(|&byte| byte == 0)
        .filter(|record| record.starts_with(b"1 "))
        .filter_map(|record| {
            let mut fields = record.splitn(9, |&byte| byte == b' ');
            let head = fields.nth(3)?;
            let index = fields.next()?;
            if matches!(head, b"100644" | b"100755" | b"120000") && index != b"160000" {
                fields.nth(3)
            } else {
                None
            }
        })
        .collect();
    let status = run(scope(vec![
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
    ]))?;
    // Explorer uses the spelling from its workspace setting. Git reports a
    // resolved root, which can differ for relative or symlinked workspace paths.
    let resolved_workspace =
        crate::app_paths::workspace_path(workspace).unwrap_or_else(|_| workspace.into());
    let mut explorer = HashMap::<_, ExplorerDecoration>::new();
    let mut files = Vec::new();
    for (mut change, path) in changes(&status) {
        change.worktree_file = tracked_files.contains(path) && std::str::from_utf8(path).is_ok();
        if change.index != '!' {
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                std::ffi::OsStr::from_bytes(path)
            };
            #[cfg(not(unix))]
            let path = {
                let _ = path;
                change.path.as_str()
            };
            if let Ok(relative) = root.join(path).strip_prefix(&resolved_workspace) {
                let decoration = ExplorerDecoration::from_change(&change);
                explorer
                    .entry(workspace.join(relative))
                    .and_modify(|current| {
                        if decoration.priority() > current.priority() {
                            *current = decoration;
                        }
                    })
                    .or_insert(decoration);
            }
        }
        files.push(change);
    }
    let counts = |cached: bool| -> Result<HashMap<String, LineStats>, String> {
        let mut args = vec!["diff", "--numstat", "-z", "--find-renames"];
        if cached {
            args.push("--cached");
        }
        Ok(stats::numstat(&run(scope(args))?))
    };
    let mut counts = [counts(true)?, counts(false)?];
    for change in &files {
        if change.index == '?' {
            counts[1].insert(
                change.path.clone(),
                stats::untracked(&root.join(&change.path)),
            );
        }
    }
    Ok(Snapshot {
        stash: Stash::latest(&root, runtime)?,
        counts,
        root,
        branch,
        tracking,
        files,
        explorer,
    })
}

pub(super) fn conflict(c: &Change) -> bool {
    c.index == 'U'
        || c.work == 'U'
        || (c.index == 'A' && c.work == 'A')
        || (c.index == 'D' && c.work == 'D')
}

#[cfg(test)]
mod status_tests;
