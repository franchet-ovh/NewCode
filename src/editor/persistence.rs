//! Settings writes, workspace selection, and restoration of saved file tabs.

use super::EditorApp;
use crate::settings::Settings;
use std::path::PathBuf;

pub(super) fn restore_open_files(
    settings: &Settings,
    images: bool,
) -> (Vec<PathBuf>, Option<PathBuf>, String) {
    let same_workspace = match (&settings.workspace, &settings.session_workspace) {
        (Some(current), Some(saved)) => {
            current == saved
                || std::fs::canonicalize(current)
                    .ok()
                    .zip(std::fs::canonicalize(saved).ok())
                    .is_some_and(|(a, b)| a == b)
        }
        (None, None) => true,
        _ => false,
    };
    if !same_workspace {
        return (Vec::new(), None, String::new());
    }
    let mut files = Vec::new();
    let mut contents = std::collections::HashMap::new();
    for path in &settings.open_files {
        if contents.contains_key(path) {
            continue;
        }
        let content = if images && super::image_viewer::Format::for_path(path).is_some() {
            path.is_file().then(String::new)
        } else {
            std::fs::read_to_string(path).ok()
        };
        if let Some(text) = content {
            files.push(path.clone());
            contents.insert(path.clone(), text);
        }
    }
    let active = settings
        .active_file
        .as_ref()
        .filter(|p| contents.contains_key(*p))
        .cloned()
        .or_else(|| files.first().cloned());
    let buffer = active
        .as_ref()
        .and_then(|p| contents.remove(p))
        .unwrap_or_default();
    (files, active, buffer)
}

impl EditorApp {
    pub(crate) fn save_settings(&self) -> bool {
        match self.save_settings_result() {
            Ok(()) => true,
            Err(error) => {
                log::warn!("Workspace settings write failed: {error}");
                false
            }
        }
    }

    pub(super) fn save_settings_result(&self) -> Result<(), String> {
        if self.settings.workspace.is_none() {
            return Ok(());
        }
        let mut settings = self.settings.clone();
        if let Some(path) = &self.container_tabs {
            super::container_attach::write_tabs(path, &self.open_files, self.active_file.clone())?;
        } else {
            settings.session_workspace = settings.workspace.clone();
            settings.open_files = self.open_files.clone();
            settings.active_file = self.active_file.clone();
        }
        crate::settings::write_workspace(&self.settings_path, &settings)
    }

    pub(super) fn choose_workspace(&mut self, ctx: &eframe::egui::Context) {
        crate::file_picker::request(
            ctx,
            crate::file_picker::Purpose::Workspace,
            self.settings.workspace.as_deref(),
        );
    }

    pub(super) fn request_workspace(&mut self, path: PathBuf) {
        let Ok(path) = path.canonicalize() else {
            self.status = "Cannot open workspace folder".into();
            return;
        };
        if self
            .settings
            .workspace
            .as_deref()
            .and_then(|p| p.canonicalize().ok())
            .as_ref()
            == Some(&path)
        {
            return;
        }
        if self.worktree_busy() || self.addons.manager_busy() {
            self.status = "Wait for the add-on operation before switching workspaces".into();
            return;
        }
        self.pending_workspace = Some(path);
    }

    pub(super) fn workspace_switch_dialog(&mut self, ctx: &eframe::egui::Context) {
        if self.pending_workspace.is_none() {
            return;
        }
        use super::close_dialog::CloseChoice;
        if !self.open_files.iter().any(|p| self.file_is_dirty(p)) {
            self.resolve_workspace_switch(CloseChoice::Discard, ctx);
            return;
        }
        let mut choice = None;
        eframe::egui::Modal::new(eframe::egui::Id::new("switch_workspace")).show(ctx, |ui| {
            ui.set_max_width((ctx.viewport_rect().width() - 40.0).min(420.0));
            ui.heading("Unsaved changes");
            ui.label("Save changes before switching workspaces?");
            ui.horizontal_wrapped(|ui| {
                for (label, action) in [
                    ("Save All", CloseChoice::Save),
                    ("Discard", CloseChoice::Discard),
                    ("Cancel", CloseChoice::Cancel),
                ] {
                    if crate::ui_theme::role_button(
                        ui,
                        label,
                        match action {
                            CloseChoice::Save => crate::ui_theme::ButtonRole::Primary,
                            CloseChoice::Discard => crate::ui_theme::ButtonRole::Destructive,
                            CloseChoice::Cancel => crate::ui_theme::ButtonRole::Quiet,
                        },
                    )
                    .clicked()
                    {
                        choice = Some(action);
                    }
                }
            });
        });
        if let Some(choice) = choice {
            self.resolve_workspace_switch(choice, ctx);
        }
    }

    pub(super) fn resolve_workspace_switch(
        &mut self,
        choice: super::close_dialog::CloseChoice,
        ctx: &eframe::egui::Context,
    ) {
        use super::close_dialog::CloseChoice;
        if matches!(choice, CloseChoice::Cancel) {
            self.pending_workspace = None;
            return;
        }
        if matches!(choice, CloseChoice::Save) {
            let dirty: Vec<_> = self
                .open_files
                .iter()
                .filter(|p| self.file_is_dirty(p))
                .cloned()
                .collect();
            if !dirty.iter().all(|p| self.save_document(p)) {
                return;
            }
        }
        if let Some(path) = self.pending_workspace.take() {
            self.switch_workspace(path, ctx);
        }
    }

    pub(super) fn switch_workspace(&mut self, path: PathBuf, ctx: &eframe::egui::Context) {
        self.switch_context(path, None, ctx);
    }

    pub(super) fn switch_context(
        &mut self,
        path: PathBuf,
        attachment: Option<crate::dev_container::attachment::Attachment>,
        ctx: &eframe::egui::Context,
    ) -> bool {
        if self.worktree_busy() || self.addons.manager_busy() {
            self.status = "Wait for the add-on operation before switching workspaces".into();
            return false;
        }
        // Read the destination before touching the current editor.
        let (mut settings, settings_path) = match crate::settings::load_workspace(Some(&path)) {
            Ok(loaded) => loaded,
            Err(error) => {
                self.status = error;
                return false;
            }
        };
        if !self.save_settings() {
            self.status = "Could not save current workspace settings; switch cancelled".into();
            return false;
        }
        if settings_path == self.settings_path {
            match crate::settings::load_workspace(Some(&path)) {
                Ok((fresh, _)) => settings = fresh,
                Err(error) => {
                    self.status = error;
                    return false;
                }
            }
        }
        let container_tabs = match attachment
            .as_ref()
            .map(super::container_attach::session_path)
            .transpose()
        {
            Ok(path) => path,
            Err(error) => {
                self.status = error;
                return false;
            }
        };
        let tab_settings =
            match super::container_attach::tab_settings(&settings, container_tabs.as_deref()) {
                Ok(settings) => settings,
                Err(error) => {
                    self.status = error;
                    return false;
                }
            };
        self.attachment_ui = Default::default();
        self.navigation = Default::default();
        let suppressed = self.addons.suppressed.clone();
        self.addons = crate::addons::Addons::default();
        self.addons.enable_update_checks();
        self.addons.suppressed = suppressed;
        self.addons
            .set_workspace_storage(settings.workspace.as_deref());
        self.addons.discover(&settings.addon_enabled);
        self.addons
            .apply_settings(&settings.addon_enabled, &settings.addon_state);
        if self.dev_container.is_attached() {
            self.dev_container.detach_attachment();
        }
        self.dev_container = attachment
            .map(crate::dev_container::DevContainer::attached)
            .unwrap_or_default();
        self.container_tabs = container_tabs;
        self.git_ui = Default::default();
        self.explorer_cache.clear();
        self.disk_changes = Default::default();
        self.settings = settings;
        self.settings_path = settings_path;
        let (files, active, buffer) =
            restore_open_files(&tab_settings, self.addons.image_viewer_enabled());
        self.open_files = files;
        self.active_file = active;
        self.buffer = buffer;
        self.dirty = false;
        self.unsaved_files.clear();
        self.document_ids.clear();
        self.document_previews.clear();
        self.source_history.clear();
        self.clear_columns();
        for path in &self.open_files {
            self.next_document_id += 1;
            self.document_ids.insert(
                path.clone(),
                eframe::egui::Id::new(("document_editor", self.next_document_id)),
            );
        }
        self.restore_image_tabs();
        self.initialize_disk_changes();
        self.preview_file = None;
        self.creation = None;
        self.deletion = None;
        self.rename_target = None;
        self.rename_text.clear();
        self.search_query.clear();
        self.workspace_search.invalidate();
        self.find_open = false;
        self.find_query.clear();
        self.find_query_snapshot.clear();
        self.find_active = None;
        self.pending_editor_cursor = None;
        self.close_confirmation = None;
        self.close_queue.clear();
        self.open_file_filter.clear();
        let keep_settings = self.sidebar_mode == super::SidebarMode::Settings
            && (!self.mobile.was_compact
                || self.mobile.panel == Some(super::mobile::MobilePanel::Settings));
        if !keep_settings {
            self.sidebar_mode = super::SidebarMode::Explorer;
        }
        self.bottom_tab = Default::default();
        if self.panels || self.configured_panels() {
            let was_compact = self.mobile.was_compact;
            self.mobile = Default::default();
            self.mobile.was_compact = was_compact;
            if keep_settings {
                self.mobile.panel = Some(super::mobile::MobilePanel::Settings);
            }
        }
        self.logs = Default::default();
        self.reveal_active_tab = true;
        *self.editor_layout_cache.lock().unwrap() = Default::default();
        // Clear panel sizes, scroll offsets, and focus belonging to the old workspace.
        ctx.memory_mut(|memory| *memory = Default::default());
        crate::ui_theme::apply(ctx, self.settings.appearance);
        let cwd = self.settings.workspace.clone();
        let runtime = self.dev_container.runtime().cloned();
        self.addons.sync(cwd.as_deref(), runtime.as_ref());
        self.reset_terminals(ctx, cwd.as_deref(), runtime.as_ref());
        self.status = format!("Workspace: {}", path.display());
        ctx.request_repaint();
        true
    }
}
