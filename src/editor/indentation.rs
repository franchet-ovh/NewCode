//! Settings UI, configuration resolution, and source-editor input integration.
use super::EditorApp;
use crate::indentation::{self, Action, Config, Overrides, Preferences};
use eframe::egui;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct State {
    pub global: Preferences,
    pub open: bool,
    workspace_scope: bool,
    kind: String,
    project: Overrides,
    project_path: PathBuf,
    checked: Option<Instant>,
    pub project_error: Option<String>,
}

fn global_path() -> Result<PathBuf, String> {
    crate::app_paths::data_root()
        .map(|p| p.join("editor-settings.toml"))
        .map_err(|e| e.to_string())
}
pub(super) fn load_global(path: &Path) -> Preferences {
    let mut preferences: Preferences = match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
            log::warn!("Invalid global editor settings: {e}");
            Preferences::default()
        }),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Cannot read global editor settings: {e}");
            }
            Preferences::default()
        }
    };
    preferences.sanitize();
    preferences
}
impl State {
    pub fn load() -> Self {
        Self {
            global: global_path().map(|p| load_global(&p)).unwrap_or_default(),
            ..Default::default()
        }
    }
    fn refresh(&mut self, path: &Path, fallback_tab: usize) {
        if self.project_path == path
            && self
                .checked
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.project_path = path.to_owned();
        self.checked = Some(Instant::now());
        match editorconfig(path, fallback_tab) {
            Ok(config) => {
                self.project = config;
                self.project_error = None;
            }
            Err(error) => {
                if self.project_error.as_ref() != Some(&error) {
                    log::warn!("{error}");
                }
                self.project_error = Some(error);
                self.project = Overrides::default();
            }
        }
    }
}
pub(super) fn editorconfig(path: &Path, fallback_tab: usize) -> Result<Overrides, String> {
    let mut properties =
        ec4rs::properties_of(path).map_err(|e| format!("Cannot load EditorConfig: {e}"))?;
    properties.use_fallbacks();
    let value = |key: &str| properties.get_raw_for_key(key).to_string();
    let tab_size = value("tab_width").parse().ok();
    let indent_size = match value("indent_size").as_str() {
        "tab" => Some(tab_size.unwrap_or(fallback_tab)),
        other => other.parse().ok(),
    };
    let mut config = Overrides {
        tab_size,
        indent_size,
        insert_spaces: match value("indent_style").as_str() {
            "space" => Some(true),
            "tab" => Some(false),
            _ => None,
        },
        ..Default::default()
    };
    config.sanitize();
    Ok(config)
}

impl EditorApp {
    pub(super) fn refresh_indentation(&mut self) {
        let Some(path) = self
            .active_file
            .as_ref()
            .filter(|path| !self.is_image_tab(path))
        else {
            return;
        };
        let base = indentation::resolve(
            indentation::file_type(path),
            &self.indentation.global,
            &Overrides::default(),
            &Preferences::default(),
        );
        self.indentation.refresh(path, base.tab_size);
    }

    pub(super) fn indent_config(&mut self) -> Config {
        self.refresh_indentation();
        self.cached_indent_config()
    }

    pub(super) fn cached_indent_config(&self) -> Config {
        let Some(path) = &self.active_file else {
            return Config::default();
        };
        let fallback = Overrides::default();
        let project = if *path == self.indentation.project_path {
            &self.indentation.project
        } else {
            &fallback
        };
        indentation::resolve(
            indentation::file_type(path),
            &self.indentation.global,
            project,
            &self.settings.editor,
        )
    }

    pub(super) fn indent_details(&self) -> String {
        let kind = self
            .active_file
            .as_deref()
            .map(indentation::file_type)
            .unwrap_or("plain");
        let mut sources = std::collections::BTreeMap::new();
        self.indentation
            .global
            .defaults
            .record_sources("Global default", &mut sources);
        if let Some(values) = self.indentation.global.file_types.get(kind) {
            values.record_sources("Global file type", &mut sources);
        }
        self.indentation
            .project
            .record_sources("EditorConfig", &mut sources);
        self.settings
            .editor
            .defaults
            .record_sources("Workspace default", &mut sources);
        if let Some(values) = self.settings.editor.file_types.get(kind) {
            values.record_sources("Workspace file type", &mut sources);
        }
        let sources = sources
            .into_iter()
            .map(|(key, source)| format!("{key}: {source}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "{sources}\nDetected: {}{}",
            self.editor_layout_cache
                .lock()
                .unwrap()
                .indentation(&self.buffer),
            self.indentation
                .project_error
                .as_ref()
                .map(|e| format!("\n{e}"))
                .unwrap_or_default()
        )
    }
    pub(super) fn apply_indent_action(
        &mut self,
        ctx: &egui::Context,
        action: Action,
        visual_column: Option<usize>,
    ) -> bool {
        let config = self.indent_config();
        let kind = self
            .active_file
            .as_deref()
            .map(indentation::file_type)
            .unwrap_or("plain");
        let before_cursor = self.source_cursor(ctx).unwrap_or_default();
        let mut cursor = before_cursor;
        let before = self.buffer.clone();
        indentation::edit(
            &mut self.buffer,
            &mut cursor,
            config,
            kind,
            action,
            visual_column,
        );
        if before == self.buffer {
            return false;
        }
        let before_columns = self.columns.take();
        self.column_drag = None;
        self.record_source_edit(
            ctx.input(|i| i.time),
            before,
            before_cursor,
            before_columns,
            cursor,
        );
        self.set_source_cursor(ctx, cursor);
        self.mark_modified();
        ctx.request_repaint();
        true
    }
    pub(super) fn open_indentation_settings(&mut self, ctx: &egui::Context) {
        self.indentation.open = true;
        ctx.request_repaint();
    }

    pub(super) fn indentation_menu(&mut self, ui: &mut egui::Ui) {
        if ui
            .add(crate::ui_theme::menu_item("Indentation Settings…"))
            .clicked()
        {
            self.open_indentation_settings(ui.ctx());
            ui.close();
        }
        for (label, spaces) in [
            ("Convert Indentation to Spaces", true),
            ("Convert Indentation to Tabs", false),
        ] {
            if ui
                .add_enabled(
                    self.text_document_active(),
                    crate::ui_theme::menu_item(label),
                )
                .clicked()
            {
                self.apply_indent_action(ui.ctx(), Action::Convert { spaces }, None);
                ui.close();
            }
        }
    }
    pub(super) fn indentation_dialog(&mut self, ctx: &egui::Context) {
        if !self.indentation.open {
            return;
        }
        let mut open = true;
        let mut changed = false;
        let active_kind = self
            .active_file
            .as_deref()
            .map(indentation::file_type)
            .unwrap_or("plain");
        egui::Window::new("Indentation Settings")
            .id(egui::Id::new("indentation_settings"))
            .open(&mut open)
            .resizable(false)
            .default_width(420.0)
            .max_width((ctx.viewport_rect().width() - 48.0).max(240.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.indentation.workspace_scope, false, "Global");
                    ui.add_enabled_ui(self.settings.workspace.is_some(), |ui| {
                        ui.selectable_value(
                            &mut self.indentation.workspace_scope,
                            true,
                            "Workspace",
                        );
                    });
                });
                if self.settings.workspace.is_none() {
                    self.indentation.workspace_scope = false;
                }
                egui::ComboBox::from_label("File type")
                    .selected_text(if self.indentation.kind.is_empty() {
                        "All file types"
                    } else {
                        &self.indentation.kind
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.indentation.kind,
                            String::new(),
                            "All file types",
                        );
                        for kind in [
                            "rust",
                            "python",
                            "javascript",
                            "typescript",
                            "json",
                            "toml",
                            "html",
                            "css",
                            "sh",
                            "sql",
                            "md",
                            "yaml",
                            "makefile",
                            "plain",
                        ] {
                            ui.selectable_value(&mut self.indentation.kind, kind.into(), kind);
                        }
                    });
                let kind = if self.indentation.kind.is_empty() {
                    active_kind
                } else {
                    &self.indentation.kind
                };
                let mut inherited = Config::default();
                if kind == "makefile" {
                    inherited.insert_spaces = false;
                }
                let workspace_scope = self.indentation.workspace_scope;
                if workspace_scope {
                    self.indentation.global.apply(kind, &mut inherited);
                    if kind == active_kind {
                        self.indentation.project.apply(&mut inherited);
                    }
                    if !self.indentation.kind.is_empty() {
                        self.settings.editor.defaults.apply(&mut inherited);
                    }
                } else if !self.indentation.kind.is_empty() {
                    self.indentation.global.defaults.apply(&mut inherited);
                }
                let prefs = if workspace_scope {
                    &mut self.settings.editor
                } else {
                    &mut self.indentation.global
                };
                let overrides = if self.indentation.kind.is_empty() {
                    &mut prefs.defaults
                } else {
                    prefs
                        .file_types
                        .entry(self.indentation.kind.clone())
                        .or_default()
                };
                ui.label("Unchecked overrides inherit the value shown.");
                if workspace_scope {
                    ui.label("Workspace overrides take priority over EditorConfig.");
                }
                egui::Grid::new("indent_settings_grid")
                    .num_columns(3)
                    .show(ui, |ui| {
                        changed |= width_control(
                            ui,
                            "Tab stop width",
                            &mut overrides.tab_size,
                            inherited.tab_size,
                        );
                        changed |= width_control(
                            ui,
                            "Indent width",
                            &mut overrides.indent_size,
                            inherited.indent_size,
                        );
                        changed |= bool_control(
                            ui,
                            "Insert spaces",
                            &mut overrides.insert_spaces,
                            inherited.insert_spaces,
                        );
                        changed |= bool_control(
                            ui,
                            "Auto indent",
                            &mut overrides.auto_indent,
                            inherited.auto_indent,
                        );
                        changed |= bool_control(
                            ui,
                            "Smart Backspace",
                            &mut overrides.smart_backspace,
                            inherited.smart_backspace,
                        );
                        changed |= bool_control(
                            ui,
                            "Smart tabs (tab mode)",
                            &mut overrides.smart_tabs,
                            inherited.smart_tabs,
                        );
                    });
                if ui
                    .add(focus_addon_support::ui_theme::control_button(
                        "Reset to inherited",
                    ))
                    .clicked()
                {
                    *overrides = Overrides::default();
                    changed = true;
                }
                ui.collapsing(format!("Active file details ({active_kind})"), |ui| {
                    ui.label(self.indent_details());
                });
                ui.separator();
                self.indentation_menu(ui);
            });
        self.indentation.open = open;
        if changed {
            self.indentation.checked = None;
            let result = if self.indentation.workspace_scope {
                if self.save_settings() {
                    Ok(())
                } else {
                    Err("Cannot save workspace indentation settings".into())
                }
            } else {
                global_path().and_then(|path| write_global(&path, &self.indentation.global))
            };
            self.status = result
                .err()
                .unwrap_or_else(|| "Indentation settings saved".into());
            ctx.request_repaint();
        }
    }
}
pub(super) fn write_global(path: &Path, preferences: &Preferences) -> Result<(), String> {
    use std::io::Write;
    let parent = path.parent().ok_or("Missing settings directory")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let text = toml::to_string_pretty(preferences).map_err(|e| e.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}
fn width_control(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut Option<usize>,
    inherited: usize,
) -> bool {
    let mut enabled = value.is_some();
    let mut changed = ui.checkbox(&mut enabled, label).changed();
    let mut width = value.unwrap_or(inherited);
    changed |= ui
        .add_enabled(enabled, egui::DragValue::new(&mut width).range(1..=256))
        .changed();
    ui.label(format!("Inherited: {inherited}"));
    ui.end_row();
    *value = enabled.then_some(width);
    changed
}
fn bool_control(ui: &mut egui::Ui, label: &str, value: &mut Option<bool>, inherited: bool) -> bool {
    let mut enabled = value.is_some();
    let mut changed = ui.checkbox(&mut enabled, label).changed();
    let mut flag = value.unwrap_or(inherited);
    changed |= ui
        .add_enabled(enabled, egui::Checkbox::without_text(&mut flag))
        .changed();
    ui.label(format!("Inherited: {inherited}"));
    ui.end_row();
    *value = enabled.then_some(flag);
    changed
}
