use super::EditorApp;
use eframe::egui;

impl EditorApp {
    pub(super) fn addon_manager_central(&mut self, ui: &mut egui::Ui) -> bool {
        let visible = self
            .addons
            .manager_central(ui, &mut self.settings.addon_enabled);
        if let Some(update) = self.addons.take_settings_update() {
            let log_level = update.log_level.is_some();
            let result = if let Some(level) = update.log_level {
                self.save_addon_log_level(&update.addon, level)
            } else {
                self.save_addon_settings(&update.addon, update.values)
            };
            self.addons.settings_saved(result, log_level);
            ui.ctx().request_repaint();
        }
        visible
    }

    fn save_addon_log_level(
        &mut self,
        id: &str,
        level: Option<crate::logging::Level>,
    ) -> Result<(), String> {
        let mut next = self.log_preferences.clone();
        match level {
            Some(level) => {
                next.addons.insert(id.into(), level);
            }
            None => {
                next.addons.remove(id);
            }
        }
        crate::logging::config::write(&self.log_preferences_path, &next)
            .map_err(|error| format!("Cannot save addon log level: {error}"))?;
        self.log_preferences = next;
        self.addons.set_log_levels(&self.log_preferences.addons);
        Ok(())
    }

    fn save_addon_settings(
        &mut self,
        id: &str,
        values: std::collections::BTreeMap<String, String>,
    ) -> Result<(), String> {
        if self.settings.workspace.is_none() {
            return Err("Open a workspace to configure this addon".into());
        }
        let previous = self.settings.addon_state.get(id).cloned();
        let mut state = previous
            .as_ref()
            .and_then(|s| s.as_object())
            .cloned()
            .unwrap_or_default();
        for (key, value) in values {
            let value = value.trim();
            if id == "agents"
                && key == "max_parallel_tasks"
                && value.parse::<std::num::NonZeroUsize>().is_err()
            {
                return Err("Maximum parallel tasks must be a whole number of at least 1".into());
            }
            if value.is_empty() {
                state.remove(&key);
            } else {
                state.insert(key, value.into());
            }
        }
        self.settings.addon_state.insert(id.into(), state.into());
        if let Err(error) = self.save_settings_result() {
            match previous {
                Some(state) => {
                    self.settings.addon_state.insert(id.into(), state);
                }
                None => {
                    self.settings.addon_state.remove(id);
                }
            }
            return Err(format!("Cannot save addon settings: {error}"));
        }
        self.addons
            .apply_settings(&self.settings.addon_enabled, &self.settings.addon_state);
        Ok(())
    }

    pub(super) fn update_addons(&mut self, ctx: &egui::Context) {
        self.addons.manager_tick(ctx, &self.settings.addon_enabled);
        self.addons
            .apply_settings(&self.settings.addon_enabled, &self.settings.addon_state);
        if let Some(path) = self.addons.take_open_workspace() {
            self.request_workspace(path);
        }
        if let Some((path, runtime)) = self.addons.take_open_container_worktree() {
            let mut runtime = crate::dev_container::Runtime::from(runtime);
            if self.dev_container.runtime() == Some(&runtime) {
                runtime.workspace_folder = path;
                self.new_terminal(ctx, None, Some(&runtime));
                self.panels = true;
                self.bottom_tab = super::logs::Tab::Terminal;
                if self.single_panel_layout(ctx.viewport_rect().width()) {
                    self.mobile.panel = Some(super::mobile::MobilePanel::Terminal);
                    self.mobile.drawer_open = false;
                }
            }
        }
        self.addons.sync(
            self.settings.workspace.as_deref(),
            self.dev_container.runtime(),
        );
        if self.addons.tick(
            ctx,
            self.dirty || !self.unsaved_files.is_empty(),
            self.sidebar_mode == super::SidebarMode::Addon
                && (!self.single_panel_layout(ctx.viewport_rect().width())
                    || (!self.mobile.drawer_open
                        && matches!(
                            self.mobile.panel,
                            Some(super::mobile::MobilePanel::LeftAddon(_))
                        ))),
        ) {
            self.git_ui.external_change();
            self.explorer_cache.clear();
            self.images.invalidate();
            // Checkout changes disk contents. Retain every unsaved editor buffer.
            let removed: Vec<_> = self
                .open_files
                .iter()
                .filter(|p| !p.is_file() && !self.file_is_dirty(p))
                .cloned()
                .collect();
            for path in removed {
                self.finish_close_file(path);
            }
            if !self.dirty
                && let Some(path) = &self.active_file
                && !self.is_image_tab(path)
            {
                match std::fs::read_to_string(path) {
                    Ok(text) => {
                        self.disk_changes.remember(
                            path,
                            text.clone(),
                            crate::filesystem::DiskVersion::read(path),
                        );
                        self.clear_columns();
                        if self.buffer != text {
                            self.source_history.remove(&self.editor_id());
                            self.buffer = text;
                        }
                    }
                    Err(error) => {
                        self.status = format!("Could not reload file after Git operation: {error}")
                    }
                }
            }
        }
    }
    pub(super) fn addon_dialogs(&mut self, ctx: &egui::Context) {
        self.addons.credential_dialog(ctx);
        self.addons.manager_dialog(ctx);
        if !self.addons.checkout_waiting() {
            return;
        }
        let mut save = false;
        let mut cancel = false;
        egui::Window::new("Save files before changing branches")
            .collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label("A Git addon operation needs to change the worktree. Save unsaved files before continuing.");
                ui.horizontal(|ui| { save = ui.add(focus_addon_support::ui_theme::control_button("Save all and continue")).clicked(); cancel = ui.add(focus_addon_support::ui_theme::control_button("Cancel")).clicked(); });
            });
        if cancel {
            self.addons.confirm_checkout(false, ctx);
        }
        if save {
            let paths: Vec<_> = self
                .open_files
                .iter()
                .filter(|p| self.file_is_dirty(p))
                .cloned()
                .collect();
            if paths.iter().all(|path| self.save_document(path)) {
                self.addons.confirm_checkout(true, ctx);
            }
        }
    }
}

#[cfg(test)]
mod tests;
