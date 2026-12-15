//! Idle Git work is bounded by known changed paths, never the entire workspace.
use super::{
    GitUi,
    actions::{Pending, RefreshReply, receive},
    fingerprint::FileVersion,
    repository::{Snapshot, git_with, snapshot_at},
    review::ReviewUpdate,
};
use crate::{
    dev_container::Runtime,
    filesystem::{DiskVersion, poll_interval},
};
use eframe::egui;
use std::{collections::BTreeMap, path::PathBuf, time::Instant};

#[derive(Default)]
pub(super) struct Polling {
    versions: BTreeMap<PathBuf, DiskVersion>,
    metadata: Vec<PathBuf>,
    pending: Option<Pending<Result<PollReply, String>>>,
    due: Option<Instant>,
    panel_frame: Option<u64>,
}
struct PollReply {
    versions: BTreeMap<PathBuf, DiskVersion>,
    metadata: Vec<PathBuf>,
    refresh: Option<RefreshReply>,
    reload_failed_review: bool,
}
impl Polling {
    pub(super) fn reset(&mut self) {
        self.versions.clear();
        self.metadata.clear();
        self.pending = None;
        self.due = None;
    }
}
fn metadata_paths(snapshot: &Snapshot, runtime: Option<&Runtime>) -> Result<Vec<PathBuf>, String> {
    let resolve = |flag| -> Result<PathBuf, String> {
        let bytes = git_with(
            &snapshot.root,
            &["rev-parse", "--path-format=absolute", flag],
            runtime,
        )?;
        let path = PathBuf::from(String::from_utf8_lossy(&bytes).trim_end());
        runtime.map_or(Ok(path.clone()), |r| r.host_path(&path))
    };
    let directory = resolve("--git-dir")?;
    let common = resolve("--git-common-dir")?;
    let mut paths = vec![
        directory.join("index"),
        directory.join("HEAD"),
        common.join("packed-refs"),
        common.join("refs/stash"),
        common.join("logs/refs/stash"),
        common.join("config"),
        common.join("shallow"),
    ];
    if let Ok(head) = std::fs::read_to_string(directory.join("HEAD"))
        && let Some(reference) = head.trim().strip_prefix("ref: ")
    {
        paths.push(common.join(reference));
    }
    if let Some(upstream) = &snapshot.tracking.upstream {
        paths.push(common.join("refs/remotes").join(upstream));
    }
    Ok(paths)
}
fn versions(
    snapshot: &Snapshot,
    metadata: &[PathBuf],
    review_path: Option<&str>,
) -> BTreeMap<PathBuf, DiskVersion> {
    metadata
        .iter()
        .cloned()
        .chain(snapshot.files.iter().flat_map(|c| {
            std::iter::once(snapshot.root.join(&c.path))
                .chain(c.old.as_ref().map(|p| snapshot.root.join(p)))
        }))
        .chain(
            snapshot
                .explorer
                .keys()
                .filter(|path| path.to_str().is_none())
                .cloned(),
        )
        .chain(review_path.map(|p| snapshot.root.join(p)))
        .map(|p| {
            let v = DiskVersion::read(&p);
            (p, v)
        })
        .collect()
}
impl GitUi {
    pub(super) fn panel_opened(&mut self, ctx: &egui::Context) {
        let frame = ctx.cumulative_frame_nr();
        if self
            .polling
            .panel_frame
            .is_none_or(|previous| frame > previous + 1)
        {
            self.refresh_requested = true;
        }
        self.polling.panel_frame = Some(frame);
    }
    pub(super) fn schedule_poll(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if self.polling.pending.is_some() {
            return;
        }
        if let Some(due) = self.polling.due
            && now < due
        {
            ctx.request_repaint_after(due - now);
            return;
        }
        let (Some(snapshot), Some(workspace)) = (self.snapshot.clone(), self.workspace.clone())
        else {
            return;
        };
        let runtime = self.runtime.clone();
        let before = self.polling.versions.clone();
        let metadata = self.polling.metadata.clone();
        let target = self.diff_target.as_ref().map(|t| t.path.clone());
        let failed = matches!(self.review_status, super::review::ReviewStatus::Failed(_));
        let review = self
            .diff
            .as_ref()
            .map(|v| (v.id, v.path.clone(), v.version.clone()));
        self.polling.pending = Some(Pending::spawn(self.ticket(), false, ctx, move || {
            let metadata = if metadata.is_empty() {
                metadata_paths(&snapshot, runtime.as_ref())?
            } else {
                metadata
            };
            let current = versions(&snapshot, &metadata, target.as_deref());
            if !before.is_empty() && before == current {
                return Ok(PollReply {
                    versions: current,
                    metadata,
                    refresh: None,
                    reload_failed_review: false,
                });
            }
            let reload_failed_review = failed && !before.is_empty();
            let index_changed =
                before.is_empty() || metadata.iter().any(|p| before.get(p) != current.get(p));
            let mut paths: Vec<String> = snapshot
                .files
                .iter()
                .flat_map(|c| std::iter::once(c.path.clone()).chain(c.old.clone()))
                .collect();
            if index_changed {
                // Index enumeration does not examine unrelated working-tree files.
                let staged = git_with(
                    &snapshot.root,
                    &["diff", "--cached", "--name-only", "-z", "--no-renames"],
                    runtime.as_ref(),
                )?;
                paths.extend(
                    staged
                        .split(|b| *b == 0)
                        .filter(|p| !p.is_empty())
                        .map(|p| String::from_utf8_lossy(p).into_owned()),
                );
            }
            paths.extend(target);
            paths.sort();
            paths.dedup();
            let invalidation = review.and_then(|(id, path, version)| {
                (FileVersion::read(&snapshot.root, &path, runtime.as_ref())
                    .map_or(true, |v| v != version))
                .then(|| ReviewUpdate::Invalidated {
                    id,
                    reason: "File or index changed. The comparison will refresh automatically."
                        .into(),
                })
            });
            // String pathspecs cannot cover non-UTF-8 names shown in Explorer.
            let scope = snapshot
                .explorer
                .keys()
                .all(|path| path.to_str().is_some())
                .then_some(paths.as_slice());
            let updated = snapshot_at(snapshot.root.clone(), &workspace, runtime.as_ref(), scope);
            let metadata = if let Ok(updated) = &updated {
                metadata_paths(updated, runtime.as_ref())?
            } else {
                metadata
            };
            // Keep the pre-read versions: changes racing the status read will be checked next cycle.
            Ok(PollReply {
                versions: current,
                metadata,
                reload_failed_review,
                refresh: Some(RefreshReply {
                    snapshot: updated,
                    invalidation,
                }),
            })
        }));
        self.polling.due = Some(now + poll_interval());
    }
    pub(super) fn poll_metadata_reply(&mut self) {
        let Some((ticket, result)) = receive(&mut self.polling.pending) else {
            return;
        };
        if ticket != self.ticket() {
            return;
        }
        match result.and_then(|r| r) {
            Ok(reply) => {
                self.review_reload |= reply.reload_failed_review;
                self.polling.versions = reply.versions;
                self.polling.metadata = reply.metadata;
                if let Some(refresh) = reply.refresh {
                    self.apply_snapshot(refresh.snapshot);
                    if let Some(update) = refresh.invalidation {
                        self.accept_review(update);
                    }
                }
            }
            Err(error) => self.apply_snapshot(Err(error)),
        }
    }
}

#[cfg(test)]
mod tests;
