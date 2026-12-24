//! Sidebar shell, activity routing, and the shared Settings panel.

use super::{EditorApp, SidebarMode};
use crate::{
    settings::Layout,
    ui_theme::{self as theme, Icon},
};
use eframe::egui;

impl EditorApp {
    pub(super) fn sidebar(&mut self, root: &mut egui::Ui) {
        let left_width = self.settings.explorer_width;
        let left_response = egui::Panel::left("explorer")
            .frame(
                egui::Frame::new()
                    .fill(theme::colors(root).panel)
                    .inner_margin(0),
            )
            .resizable(true)
            .default_size(left_width)
            .size_range(150.0..=500.0)
            .show(root, |ui| {
                self.sidebar_content(ui);
            });
        self.settings.explorer_width = left_response.response.rect.width().max(150.0);
    }

    fn settings_panel(&mut self, ui: &mut egui::Ui) {
        let compact = super::mobile::is_compact(ui.ctx().viewport_rect().width());
        let control_height = if compact {
            44.0
        } else {
            theme::metrics(ui).control_height
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(360.0));
            ui.spacing_mut().item_spacing.y = theme::metrics(ui).spacing;
            if !compact {
                ui.heading("Settings");
            }
            theme::card(ui, |ui| {
                ui.label(egui::RichText::new("Appearance").strong());
                theme::text(ui, "Saved per workspace", focus_addon_sdk::TextRole::Muted);
                let mut selected = self.settings.appearance;
                let label = theme::APPEARANCE_PRESETS
                    .iter()
                    .find(|(appearance, _)| *appearance == selected)
                    .map_or("", |(_, label)| *label);
                ui.scope(|ui| {
                    ui.spacing_mut().interact_size.y = control_height;
                    egui::ComboBox::from_id_salt("settings_appearance")
                        .width(ui.available_width())
                        .truncate()
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            for (appearance, label) in theme::APPEARANCE_PRESETS {
                                if ui
                                    .add_sized(
                                        [ui.available_width(), control_height],
                                        egui::Button::selectable(selected == appearance, label),
                                    )
                                    .clicked()
                                {
                                    selected = appearance;
                                }
                            }
                        });
                });
                if selected != self.settings.appearance {
                    self.select_appearance(ui.ctx(), selected);
                }
            });
            theme::card(ui, |ui| {
                ui.label(egui::RichText::new("Layout").strong());
                let current = if self.panels {
                    Layout::Panels
                } else {
                    Layout::Normal
                };
                let mut selected = current;
                ui.scope(|ui| {
                    ui.spacing_mut().interact_size.y = control_height;
                    egui::ComboBox::from_id_salt("settings_layout")
                        .width(ui.available_width())
                        .truncate()
                        .selected_text(current.label())
                        .show_ui(ui, |ui| {
                            for layout in [Layout::Normal, Layout::Panels] {
                                if ui
                                    .add_sized(
                                        [ui.available_width(), control_height],
                                        egui::Button::selectable(current == layout, layout.label()),
                                    )
                                    .clicked()
                                {
                                    selected = layout;
                                }
                            }
                        });
                });
                if selected != current {
                    self.select_layout(ui.ctx(), selected);
                }
            });
            theme::card(ui, |ui| {
                ui.label(egui::RichText::new("Editor").strong());
                if ui
                    .add_sized(
                        [ui.available_width(), control_height],
                        theme::control_button("Indentation settings…"),
                    )
                    .clicked()
                {
                    self.open_indentation_settings(ui.ctx());
                }
            });
            theme::card(ui, |ui| {
                ui.strong("Logging");
                theme::text(
                    ui,
                    "Restart the editor to apply. Command-line --log-level and RUST_LOG take precedence.",
                    focus_addon_sdk::TextRole::Muted,
                );
                let mut selected = self.log_preferences.editor;
                let label = selected.map_or("Use launch default", crate::logging::Level::label);
                ui.scope(|ui| {
                    ui.spacing_mut().interact_size.y = control_height;
                    egui::ComboBox::from_id_salt("settings_editor_log_level")
                        .width(ui.available_width())
                        .truncate()
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            if ui
                                .add_sized(
                                    [ui.available_width(), control_height],
                                    egui::Button::selectable(
                                        selected.is_none(),
                                        "Use launch default",
                                    ),
                                )
                                .clicked()
                            {
                                selected = None;
                            }
                            for level in crate::logging::Level::ALL {
                                if ui
                                    .add_sized(
                                        [ui.available_width(), control_height],
                                        egui::Button::selectable(
                                            selected == Some(level),
                                            level.label(),
                                        ),
                                    )
                                    .clicked()
                                {
                                    selected = Some(level);
                                }
                            }
                        });
                });
                if selected != self.log_preferences.editor {
                    self.save_editor_log_level(ui.ctx(), selected);
                }
            });
            theme::card(ui, |ui| {
                ui.strong("Updates");
                self.updates.settings_controls(ui, control_height);
            });
        });
    }

    pub(super) fn save_editor_log_level(
        &mut self,
        ctx: &egui::Context,
        level: Option<crate::logging::Level>,
    ) {
        let mut next = self.log_preferences.clone();
        next.editor = level;
        match crate::logging::config::write(&self.log_preferences_path, &next) {
            Ok(()) => {
                self.log_preferences = next;
                self.status = "Editor log level saved. Restart the editor to apply.".into();
            }
            Err(error) => {
                self.status = format!("Could not save editor log level: {error}");
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn select_layout(&mut self, ctx: &egui::Context, layout: Layout) {
        self.settings.layout = layout;
        self.panels_launch_override = false;
        if let Err(error) = self.save_settings_result() {
            log::warn!("Workspace settings write failed: {error}");
            self.status = format!("Could not save layout: {error}");
        } else if self.settings.workspace.is_some() {
            self.status = "Workspace layout saved".into();
        }
        ctx.request_repaint();
    }

    pub(super) fn sidebar_content(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut reload_explorer = false;
        if matches!(
            self.sidebar_mode,
            SidebarMode::Explorer | SidebarMode::Search
        ) {
            let colors = theme::colors(ui);
            let height = theme::metrics(ui).panel_header_height;
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), height),
                egui::Sense::hover(),
            );
            ui.painter().rect_filled(rect, 0.0, colors.chrome);
            ui.painter().text(
                rect.left_center() + egui::vec2(13.0, 0.0),
                egui::Align2::LEFT_CENTER,
                if ui.available_width() < 240.0 && self.sidebar_mode == SidebarMode::Explorer {
                    ""
                } else if self.sidebar_mode == SidebarMode::Explorer {
                    "EXPLORER"
                } else {
                    "SEARCH"
                },
                egui::FontId::proportional(10.0),
                colors.muted,
            );
            if self.sidebar_mode == SidebarMode::Explorer {
                let actions = egui::Rect::from_min_max(
                    egui::pos2(
                        rect.right()
                            - (3.0 * ui.spacing().interact_size.y
                                + 2.0 * ui.spacing().item_spacing.x
                                + 8.0),
                        rect.top(),
                    ),
                    rect.max - egui::vec2(8.0, 0.0),
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(actions)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    |ui| {
                        if theme::action_button(
                            ui,
                            Icon::Refresh,
                            "",
                            focus_addon_sdk::ButtonRole::Secondary,
                        )
                        .on_hover_text("Reload Explorer")
                        .clicked()
                        {
                            self.explorer_cache.clear();
                            reload_explorer = true;
                        }
                        if theme::action_button(
                            ui,
                            Icon::NewFolder,
                            "",
                            focus_addon_sdk::ButtonRole::Secondary,
                        )
                        .on_hover_text("New folder")
                        .clicked()
                        {
                            self.create_entry(true);
                        }
                        if theme::action_button(
                            ui,
                            Icon::NewFile,
                            "",
                            focus_addon_sdk::ButtonRole::Secondary,
                        )
                        .on_hover_text("New file")
                        .clicked()
                        {
                            self.create_entry(false);
                        }
                    },
                );
            }
        }
        egui::Frame::new()
            .inner_margin(if self.sidebar_mode == SidebarMode::Explorer {
                egui::Margin::ZERO
            } else {
                egui::Margin::symmetric(8, 4)
            })
            .show(ui, |ui| {
                if self.sidebar_mode != SidebarMode::Explorer {
                    ui.spacing_mut().item_spacing.y = 4.0;
                }
                match self.sidebar_mode {
                    SidebarMode::AddonManager => self
                        .addons
                        .manager_sidebar(ui, &mut self.settings.addon_enabled),
                    SidebarMode::Addon => self.addons.sidebar(ui),
                    SidebarMode::Git => {
                        if let Some(path) = self.git_ui.ui(
                            ui,
                            self.settings.workspace.as_deref(),
                            self.dev_container.runtime(),
                        ) {
                            self.open_file(path);
                        }
                    }
                    SidebarMode::Explorer => {
                        self.git_ui.explorer_visible(ui.ctx(), reload_explorer);
                        if self.git_ui.take_explorer_changed() {
                            self.explorer_cache.clear();
                        }
                        self.explorer_panel(ui);
                    }
                    SidebarMode::Settings => self.settings_panel(ui),
                    SidebarMode::Search => {
                        self.search_panel(ui);
                    }
                }
            });
    }
}
