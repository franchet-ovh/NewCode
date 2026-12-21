//! Document lifecycle, one replaceable preview, and inactive unsaved buffers.
use super::EditorApp;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenMode {
    Preview,
    Permanent,
    Activate,
}

impl EditorApp {
    pub(super) fn editor_id(&self) -> eframe::egui::Id {
        self.active_file
            .as_ref()
            .and_then(|path| self.document_ids.get(path))
            .copied()
            .unwrap_or_else(|| eframe::egui::Id::new("main_editor_text"))
    }

    pub(super) fn open_file(&mut self, path: PathBuf) -> bool {
        self.open_document(path, OpenMode::Permanent)
    }
    pub(super) fn preview_file(&mut self, path: PathBuf) -> bool {
        self.open_document(path, OpenMode::Preview)
    }
    pub(super) fn activate_file(&mut self, path: PathBuf) -> bool {
        self.open_document(path, OpenMode::Activate)
    }
    pub(super) fn keep_preview(&mut self, path: &Path) {
        log::debug!("Pin preview path={}", path.display());
        if self.preview_file.as_deref() == Some(path) {
            self.preview_file = None;
        }
    }
    pub(super) fn mark_modified(&mut self) {
        log::debug!("Document edited");
        self.dirty = true;
        if let Some(path) = self.active_file.clone() {
            self.keep_preview(&path);
        }
    }
    pub(super) fn file_is_dirty(&self, path: &Path) -> bool {
        (self.active_file.as_deref() == Some(path) && self.dirty)
            || self.unsaved_files.contains_key(path)
    }

    fn open_document(&mut self, path: PathBuf, mode: OpenMode) -> bool {
        self.addons.detail = false;
        self.addons.dismiss_manager_detail();
        log::debug!("Open document path={} mode={mode:?}", path.display());
        if self.active_file.as_ref() == Some(&path) {
            if mode == OpenMode::Permanent || self.dirty {
                self.keep_preview(&path);
            }
            self.git_ui.dismiss_diff();
            self.reveal_active_tab = true;
            self.mobile_document_opened();
            return true;
        }
        // Read before changing tabs or taking the outgoing buffer: failed opens
        // must leave the current file, preview slot, and unsaved edits intact.
        let dirty = self.unsaved_files.contains_key(&path);
        let existing = self.open_files.contains(&path);
        let image_format = self
            .document_ids
            .get(&path)
            .and_then(|id| self.images.format(*id))
            .or_else(|| {
                (!existing && self.addons.image_viewer_enabled())
                    .then(|| super::image_viewer::Format::for_path(&path))
                    .flatten()
            });
        let disk_version = image_format
            .is_none()
            .then(|| crate::filesystem::DiskVersion::read(&path));
        let content = if image_format.is_some() {
            String::new()
        } else {
            match self
                .unsaved_files
                .get(&path)
                .cloned()
                .or_else(|| self.disk_changes.cached_text(&path))
                .map(Ok)
                .unwrap_or_else(|| fs::read_to_string(&path))
            {
                Ok(content) => content,
                Err(error) => {
                    self.status = format!("Could not open file: {error}");
                    log::warn!("Document read failed kind={:?}", error.kind());
                    return false;
                }
            }
        };
        self.clear_columns();
        if self.dirty
            && let Some(outgoing) = self.active_file.clone()
        {
            self.keep_preview(&outgoing);
            self.unsaved_files
                .insert(outgoing, std::mem::take(&mut self.buffer));
        }
        if mode == OpenMode::Preview && !existing {
            let replacement = self.preview_file.take().and_then(|preview| {
                if self.file_is_dirty(&preview) {
                    return None;
                }
                if let Some(id) = self.document_ids.remove(&preview) {
                    self.source_history.remove(&id);
                    self.document_previews.forget(id);
                    self.images.forget(id);
                }
                self.disk_changes.forget(&preview);
                self.open_files.iter().position(|open| open == &preview)
            });
            if let Some(index) = replacement {
                self.open_files[index] = path.clone();
            } else {
                self.open_files.push(path.clone());
            }
            self.preview_file = Some(path.clone());
        } else if !existing {
            self.open_files.push(path.clone());
        }
        if mode == OpenMode::Permanent || dirty {
            self.keep_preview(&path);
        }
        if !self.document_ids.contains_key(&path) {
            self.next_document_id += 1;
            self.document_ids.insert(
                path.clone(),
                eframe::egui::Id::new(("document_editor", self.next_document_id)),
            );
        }
        self.unsaved_files.remove(&path);
        if let Some(format) = image_format {
            self.images.register(self.document_ids[&path], format);
        } else if !existing && let Some(disk_version) = disk_version {
            self.disk_changes
                .remember(&path, content.clone(), disk_version);
        }
        self.active_file = Some(path);
        self.buffer = content;
        self.dirty = dirty;
        self.pending_editor_cursor = None;
        self.find_active = None;
        self.find_query_snapshot.clear();
        self.reveal_active_tab = true;
        self.git_ui.dismiss_diff();
        self.status = "File opened".into();
        self.mobile_document_opened();
        true
    }

    pub(super) fn save_file(&mut self) {
        if let Some(path) = self.active_file.clone() {
            self.save_document(&path);
        }
    }
    pub(super) fn save_document(&mut self, path: &Path) -> bool {
        if self.is_image_tab(path) {
            return false;
        }
        if self.worktree_busy() {
            self.status = "Wait for the Git operation before saving files".into();
            return false;
        }
        log::debug!("Save document path={}", path.display());
        let active = self.active_file.as_deref() == Some(path);
        let content = if active {
            &self.buffer
        } else if let Some(content) = self.unsaved_files.get(path) {
            content
        } else {
            return true;
        };
        let content = content.clone();
        if self.disk_save_conflict(path) {
            return false;
        }
        match fs::write(path, &content) {
            Ok(()) => {
                if active {
                    self.dirty = false;
                }
                self.unsaved_files.remove(path);
                self.disk_changes.remember(
                    path,
                    content,
                    crate::filesystem::DiskVersion::read(path),
                );
                self.git_ui.external_change();
                if let Some(provider) = &mut self.addons.language {
                    provider.saved(path);
                }
                self.status = format!("Saved {}", path.display());
                true
            }
            Err(error) => {
                self.status = format!("Save failed: {error}");
                log::warn!("Document save failed kind={:?}", error.kind());
                false
            }
        }
    }

    pub(super) fn close_file(&mut self, path: PathBuf) {
        log::debug!(
            "Close document path={} modified={}",
            path.display(),
            self.file_is_dirty(&path)
        );
        self.close_tabs(super::close_dialog::CloseTabs::File(path));
    }
    pub(super) fn finish_close_file(&mut self, path: PathBuf) {
        let Some(index) = self.open_files.iter().position(|open| *open == path) else {
            return;
        };
        let diff_active = self.git_ui.diff_active();
        let was_active = self.active_file.as_ref() == Some(&path);
        self.open_files.remove(index);
        self.disk_changes.forget(&path);
        if let Some(id) = self.document_ids.remove(&path) {
            self.source_history.remove(&id);
            self.document_previews.forget(id);
            self.images.forget(id);
        }
        self.unsaved_files.remove(&path);
        self.keep_preview(&path);
        if self.close_confirmation.as_ref() == Some(&path) {
            self.close_confirmation = None;
        }
        if was_active {
            self.clear_columns();
            self.active_file = None;
            self.buffer.clear();
            self.dirty = false;
            self.pending_editor_cursor = None;
            self.find_open = false;
            self.find_active = None;
            if !self.open_files.is_empty() {
                let next = self.open_files[index.min(self.open_files.len() - 1)].clone();
                self.activate_file(next);
            } else {
                self.status = "File closed".into();
            }
        } else {
            self.status = "File closed".into();
        }
        if diff_active {
            self.git_ui.activate_diff();
        }
    }
}
