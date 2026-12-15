//! Confirmed worktree changes executed under the Source Control mutation lease.
use super::{
    GitUi,
    actions::Action,
    repository::{Change, changes, git_with, git_with_env},
};
use crate::dev_container::Runtime;
use eframe::egui;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stash {
    oid: String,
    pub(super) subject: String,
}

impl Stash {
    pub(super) fn latest(root: &Path, runtime: Option<&Runtime>) -> Result<Option<Self>, String> {
        let bytes = git_with(
            root,
            &["stash", "list", "-1", "--format=%H%x00%gs"],
            runtime,
        )?;
        Ok(String::from_utf8_lossy(&bytes)
            .trim_end_matches('\n')
            .split_once('\0')
            .map(|(oid, subject)| Self {
                oid: oid.into(),
                subject: subject.into(),
            }))
    }
}

pub(super) enum WorktreeAction {
    Restore(String),
    Stash(String),
    Pop(Stash),
}

impl Change {
    pub(super) fn can_restore(&self) -> bool {
        self.old.is_none() && self.index == ' ' && matches!(self.work, 'M' | 'D' | 'T')
    }

    pub(super) fn can_stash(&self) -> bool {
        self.old.is_none()
            && matches!(self.index, ' ' | 'M' | 'D' | 'T')
            && matches!(self.work, ' ' | 'M' | 'D' | 'T')
            && (self.index, self.work) != (' ', ' ')
            && !super::repository::conflict(self)
    }
}

impl WorktreeAction {
    fn title(&self) -> &'static str {
        match self {
            Self::Restore(_) => "Restore from HEAD",
            Self::Stash(_) => "Stash file",
            Self::Pop(_) => "Unstash latest (whole entry)",
        }
    }

    pub(super) fn run(
        &self,
        root: &Path,
        runtime: Option<&Runtime>,
        dirty: &[PathBuf],
    ) -> (Result<(), String>, &'static str, &'static str) {
        let result = self.apply(root, runtime, dirty);
        let success = match self {
            Self::Restore(_) => "File restored from HEAD",
            Self::Stash(_) => "File stashed",
            Self::Pop(_) => "Latest stash applied",
        };
        (result, success, "Worktree operation failed")
    }

    fn apply(
        &self,
        root: &Path,
        runtime: Option<&Runtime>,
        dirty: &[PathBuf],
    ) -> Result<(), String> {
        let git = |args: &[&str]| git_with(root, args, runtime);
        let path = match self {
            Self::Restore(path) | Self::Stash(path) => path,
            Self::Pop(expected) => {
                // Git's three-way merge can follow renames on the current branch.
                check_dirty(root, dirty)?;
                // Pop with --index can clear pre-existing staging even when it fails.
                if !git(&[
                    "diff-index",
                    "--cached",
                    "--ignore-submodules=none",
                    "--name-only",
                    "-z",
                    "HEAD",
                    "--",
                ])?
                .is_empty()
                {
                    return Err("Commit, stash, or unstage existing staged changes before applying the stash.".into());
                }
                if Stash::latest(root, runtime)?.as_ref().map(|s| &s.oid) != Some(&expected.oid) {
                    return Err("The latest stash changed. Refresh and retry.".into());
                }
                return git(&["stash", "pop", "--index"]).map(|_| ());
            }
        };
        let target = root.join(path);
        check_dirty(&target, dirty)?;
        if target
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
        {
            return Err("A directory occupies this file path. Move it before continuing.".into());
        }
        // Read the full status so a rename involving this path remains visible.
        let status = git(&[
            "status",
            "--porcelain=v1",
            "-z",
            "--renames",
            "--untracked-files=all",
        ])?;
        let mut matching = changes(&status).filter(|(_, raw)| *raw == path.as_bytes());
        let Some((change, _)) = matching.next() else {
            return Err("The file has no eligible saved changes. Refresh and retry.".into());
        };
        let restoring = matches!(self, Self::Restore(_));
        if matching.next().is_some()
            || !(if restoring {
                change.can_restore()
            } else {
                change.can_stash()
            })
        {
            return Err(
                "The file status changed or is ineligible for this action. Refresh and retry."
                    .into(),
            );
        }
        let head = git(&["rev-parse", "--verify", "HEAD"])?;
        let head = std::str::from_utf8(&head)
            .map_err(|e| e.to_string())?
            .trim_end();
        let tree = git(&["ls-tree", "-z", head, "--", path])?;
        let tree_entry = tree.iter().position(|&byte| byte == b'\t').and_then(|tab| {
            let name = &tree[tab + 1..];
            let entry = std::str::from_utf8(&tree[..tab]).ok()?;
            let mut fields = entry.split(' ');
            let mode = fields.next()?;
            let kind = fields.next()?;
            let oid = fields.next()?;
            (name.strip_suffix(&[0]) == Some(path.as_bytes()) && kind == "blob")
                .then_some((mode, oid))
        });
        let Some((mode, oid)) = tree_entry else {
            return Err("This action requires a tracked file present in HEAD.".into());
        };
        if restoring {
            let expected = format!("{mode} {oid} 0\t{path}\0");
            if git(&["ls-files", "--stage", "-z", "--", path])? != expected.as_bytes()
                || git(&["rev-parse", "--verify", "HEAD"])? != format!("{head}\n").as_bytes()
            {
                return Err("HEAD or the index entry changed. Refresh and retry.".into());
            }
            return git(&["restore", "--source=HEAD", "--worktree", "--", path]).map(|_| ());
        }
        stash_file(root, runtime, head, path, change.index != ' ')
    }
}

fn check_dirty(target: &Path, dirty: &[PathBuf]) -> Result<(), String> {
    let target_alias = target.canonicalize().ok();
    for path in dirty {
        // Preserve the name of a symlink, and resolve the parent of a deleted file.
        let lexical = std::path::absolute(path).ok().and_then(|absolute| {
            absolute.ancestors().skip(1).find_map(|ancestor| {
                let suffix = absolute.strip_prefix(ancestor).ok()?;
                Some(ancestor.canonicalize().ok()?.join(suffix))
            })
        });
        let resolved = path.canonicalize().ok();
        let overlaps = |other: &Path| {
            std::iter::once(path.as_path())
                .chain(lexical.as_deref())
                .chain(resolved.as_deref())
                .any(|candidate| candidate.starts_with(other) || other.starts_with(candidate))
        };
        if overlaps(target) || target_alias.as_deref().is_some_and(overlaps) {
            return Err(format!(
                "Save or discard unsaved edits in {} before continuing.",
                path.display()
            ));
        }
    }
    Ok(())
}

enum TemporaryIndex<'a> {
    Local(tempfile::TempDir),
    Container {
        runtime: &'a Runtime,
        directory: PathBuf,
    },
}

impl<'a> TemporaryIndex<'a> {
    fn new(runtime: Option<&'a Runtime>) -> Result<Self, String> {
        if let Some(runtime) = runtime {
            let output = runtime
                .command("mktemp")
                .args(["-d", "/tmp/focus-stash.XXXXXXXX"])
                .output()
                .map_err(|error| error.to_string())?;
            if !output.status.success() {
                return Err(String::from_utf8_lossy(&output.stderr).trim().into());
            }
            let directory = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
            let directory = PathBuf::from(directory.trim_end());
            if directory.parent() != Some(Path::new("/tmp"))
                || !directory
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.strip_prefix("focus-stash.").is_some_and(|suffix| {
                            suffix.len() == 8
                                && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                        })
                    })
            {
                return Err("Git container returned an invalid temporary directory.".into());
            }
            Ok(Self::Container { runtime, directory })
        } else {
            tempfile::tempdir()
                .map(Self::Local)
                .map_err(|error| error.to_string())
        }
    }

    fn path(&self) -> PathBuf {
        match self {
            Self::Local(directory) => directory.path().join("index"),
            Self::Container { directory, .. } => directory.join("index"),
        }
    }
}

impl Drop for TemporaryIndex<'_> {
    fn drop(&mut self) {
        if let Self::Container { runtime, directory } = self {
            let _ = runtime
                .command("rm")
                .args(["-f", "--"])
                .arg(directory.join("index"))
                .output();
            let _ = runtime.command("rmdir").arg(directory).output();
        }
    }
}

fn stash_file(
    root: &Path,
    runtime: Option<&Runtime>,
    head: &str,
    path: &str,
    staged: bool,
) -> Result<(), String> {
    let git = |args: &[&str]| git_with(root, args, runtime);
    let read_entry = || git(&["ls-files", "--stage", "-z", "--", path]);
    let entry = read_entry()?;
    // A pathspec limits cleanup, but Git can still record unrelated staged
    // changes in the stash. Seed a private index with HEAD and this entry only.
    let temporary = TemporaryIndex::new(runtime)?;
    let index = temporary.path();
    let index = index
        .to_str()
        .ok_or("The temporary Git index path is not UTF-8.")?;
    let isolated = |args: &[&str]| {
        git_with_env(
            root,
            args,
            runtime,
            &[("GIT_INDEX_FILE".into(), index.into())],
        )
    };
    isolated(&["read-tree", head])?;
    if staged {
        if entry.is_empty() {
            if !root
                .join(path)
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(
                    "The staged deletion has a working-tree replacement. Move it before stashing."
                        .into(),
                );
            }
            isolated(&["update-index", "--force-remove", "--", path])?;
        } else {
            let entry = std::str::from_utf8(&entry).map_err(|e| e.to_string())?;
            let (metadata, name) = entry
                .split_once('\t')
                .ok_or("Could not read the file's index entry.")?;
            let mut fields = metadata.split(' ');
            let mode = fields.next().unwrap_or_default();
            let oid = fields.next().unwrap_or_default();
            if name.strip_suffix('\0') != Some(path)
                || fields.next() != Some("0")
                || mode == "160000"
            {
                return Err("The file's index entry is no longer eligible.".into());
            }
            isolated(&[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{oid},{path}"),
            ])?;
        }
    }
    let before = Stash::latest(root, runtime)?;
    if staged && entry.is_empty() {
        // A staged deletion cannot match a pathspec in the private index.
        // It is the only staged change there, so limit the stash to staged changes.
        isolated(&["stash", "push", "--staged"])?;
    } else {
        isolated(&["stash", "push", "--", path])?;
    }
    if Stash::latest(root, runtime)? == before {
        return Err("Git did not create a stash. Refresh and retry.".into());
    }
    if staged {
        let reset = || -> Result<(), String> {
            if read_entry()? != entry
                || git(&["rev-parse", "--verify", "HEAD"])? != format!("{head}\n").as_bytes()
            {
                return Err("HEAD or the index entry changed during the operation.".into());
            }
            git(&[
                "restore",
                &format!("--source={head}"),
                "--staged",
                "--",
                path,
            ])?;
            Ok(())
        };
        reset().map_err(|error| {
            format!("The file was stashed, but its staged changes could not be cleared. {error}")
        })?;
    }
    Ok(())
}

impl GitUi {
    pub(crate) fn worktree_busy(&self) -> bool {
        self.worktree_busy
    }

    pub(super) fn stash_controls(&mut self, ui: &mut egui::Ui) {
        if let Some(stash) = self.snapshot.as_ref().and_then(|s| s.stash.as_ref()) {
            ui.add(egui::Label::new(&stash.subject).truncate())
                .on_hover_text(&stash.subject);
            let action = WorktreeAction::Pop(stash.clone());
            if ui
                .add_enabled(!self.busy(), egui::Button::new(action.title()))
                .clicked()
            {
                self.worktree_confirmation = Some(action);
            }
        }
    }

    pub(crate) fn confirm_worktree(&mut self, ctx: &egui::Context, dirty: &[PathBuf]) {
        let Some(action) = self.worktree_confirmation.take() else {
            return;
        };
        let mut confirmed = false;
        let modal = egui::Modal::new(egui::Id::new("git_worktree_confirmation")).show(ctx, |ui| {
            ui.heading(action.title());
            match &action {
                WorktreeAction::Restore(path) => ui.label(format!("Discard saved changes to {path} and restore it from HEAD?")),
                WorktreeAction::Stash(path) => ui.label(format!("Stash both staged and unstaged changes to {path}?")),
                WorktreeAction::Pop(stash) => ui.label(format!("Apply and remove the latest stash if it succeeds? This applies the whole entry, which can include multiple files.\n\n{}", stash.subject)),
            };
            ui.horizontal(|ui| {
                confirmed = ui.add_enabled(!self.busy(), egui::Button::new("Confirm")).clicked();
                if ui.button("Cancel").clicked() { ui.close(); }
            });
        });
        if confirmed {
            self.start(Action::Worktree(action, dirty.to_vec()), ctx);
        } else if !modal.should_close() {
            self.worktree_confirmation = Some(action);
        }
    }
}

#[cfg(test)]
mod tests;
