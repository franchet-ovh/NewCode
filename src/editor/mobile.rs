//! Single-pane workspace navigation for compact and opt-in layouts.
use super::{EditorApp, SidebarMode, logs::Tab, terminal_input};
use crate::{settings::Layout, ui_theme as theme};
use eframe::egui;
use focus_addon_sdk::Panel;
use std::collections::BTreeSet;

type AddonPanel = (String, String, Panel);

pub(super) const BREAKPOINT: f32 = 900.0;

pub(super) fn is_compact(width: f32) -> bool {
    width < BREAKPOINT
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MobilePanel {
    Editor,
    Explorer,
    Search,
    Git,
    Terminal,
    Logs,
    Problems,
    Manager,
    Settings,
    Harness,
    LeftAddon(String),
    RightAddon(String),
}

#[derive(Default)]
pub(super) struct MobileState {
    pub panel: Option<MobilePanel>,
    pub drawer_open: bool,
    pub was_compact: bool,
    pub outline_open: Option<bool>,
    addon_details: BTreeSet<String>,
}

impl EditorApp {
    pub(super) fn configured_panels(&self) -> bool {
        self.panels_launch_override || self.settings.layout == Layout::Panels
    }

    pub(super) fn apply_workspace_layout(&mut self, ctx: &egui::Context) {
        let panels = self.configured_panels();
        if panels == self.panels {
            return;
        }
        self.panels = panels;
        self.mobile.drawer_open = false;
        if self.sidebar_mode == SidebarMode::Settings {
            self.mobile.panel = Some(MobilePanel::Settings);
        }
        if let Some(id) = ctx.memory(|memory| memory.focused()) {
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
        terminal_input::release_focus(ctx);
        self.addons.hide_surfaces_except(&[]);
    }

    pub(super) fn single_panel_layout(&self, width: f32) -> bool {
        self.panels || is_compact(width)
    }

    fn harness_panel<'a>(&self, addons: &'a [AddonPanel]) -> Option<(&'a str, Panel)> {
        let id = self
            .settings
            .addon_state
            .get("agents")?
            .get("harness")?
            .as_str()?;
        addons
            .iter()
            .find(|entry| entry.0 == id)
            .map(|entry| (entry.0.as_str(), entry.2))
    }

    fn select_left_panel(&mut self, id: &str, ctx: &egui::Context) {
        self.sidebar_mode = SidebarMode::Addon;
        if self.addons.active.as_deref() == Some(id) {
            return;
        }
        if self.panels
            && let Some(previous) = &self.addons.active
        {
            if self.addons.detail {
                self.mobile.addon_details.insert(previous.clone());
            } else {
                self.mobile.addon_details.remove(previous);
            }
        }
        self.addons.activate(id.to_owned(), ctx);
        if self.panels && self.addons.active.as_deref() == Some(id) {
            self.addons.detail = self.mobile.addon_details.contains(id);
        }
    }

    fn default_mobile_panel(&self) -> MobilePanel {
        if self.active_file.is_some() || self.git_ui.diff_active() {
            MobilePanel::Editor
        } else {
            MobilePanel::Explorer
        }
    }

    pub(super) fn mobile_document_opened(&mut self) {
        if self.mobile.was_compact || self.panels {
            self.mobile.panel = Some(MobilePanel::Editor);
            if self.sidebar_mode == SidebarMode::Settings {
                self.sidebar_mode = SidebarMode::Explorer;
            }
        }
    }

    pub(super) fn select_mobile_panel(&mut self, panel: MobilePanel, ctx: &egui::Context) {
        if let Some(id) = ctx.memory(|memory| memory.focused()) {
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
        match &panel {
            MobilePanel::Explorer => self.sidebar_mode = SidebarMode::Explorer,
            MobilePanel::Search => self.sidebar_mode = SidebarMode::Search,
            MobilePanel::Git => self.sidebar_mode = SidebarMode::Git,
            MobilePanel::Settings => self.sidebar_mode = SidebarMode::Settings,
            MobilePanel::Manager => {
                self.sidebar_mode = SidebarMode::AddonManager;
                let had_detail = self.addons.manager_has_detail();
                self.addons.open_manager();
                if !had_detail {
                    self.addons.dismiss_manager_detail();
                }
                self.addons.take_manager_request();
            }
            MobilePanel::LeftAddon(id) => self.select_left_panel(id, ctx),
            MobilePanel::Harness => {
                let addons = self.addons.panel_entries();
                if let Some((id, Panel::Left)) = self.harness_panel(&addons) {
                    self.select_left_panel(id, ctx);
                }
            }
            MobilePanel::RightAddon(id) => {
                if !self.panels {
                    self.settings.selected_right_addon = Some(id.clone());
                }
            }
            MobilePanel::Terminal => self.bottom_tab = Tab::Terminal,
            MobilePanel::Logs => self.bottom_tab = Tab::Logs,
            MobilePanel::Problems => self.bottom_tab = Tab::Problems,
            MobilePanel::Editor => {
                // Desktop central content follows the sidebar selection. Returning
                // from the phone's Editor must keep the document in the center.
                self.sidebar_mode = SidebarMode::Explorer;
            }
        }
        self.mobile.panel = Some(panel);
        self.mobile.drawer_open = false;
        self.prepare_panel_input(ctx, true);
        ctx.request_repaint();
    }

    /// Clear geometry as well as focus: input routing happens before the next layout.
    pub(super) fn prepare_panel_input(&mut self, ctx: &egui::Context, compact: bool) {
        let changed_layout = compact != self.mobile.was_compact;
        let terminal_visible = !changed_layout
            && (!compact
                || (!self.mobile.drawer_open && self.mobile.panel == Some(MobilePanel::Terminal)));
        if !terminal_visible {
            terminal_input::release_focus(ctx);
        }
        if changed_layout || (compact && self.mobile.drawer_open) {
            self.addons.hide_surfaces_except(&[]);
        } else if compact {
            match &self.mobile.panel {
                Some(MobilePanel::LeftAddon(id)) if !self.addons.detail => {
                    self.addons.hide_surfaces_except(&[id]);
                }
                Some(MobilePanel::RightAddon(id)) => self.addons.hide_surfaces_except(&[id]),
                Some(MobilePanel::Harness) => {
                    let addons = self.addons.panel_entries();
                    if let Some((id, side)) = self.harness_panel(&addons)
                        && (side == Panel::Right || !self.addons.detail)
                    {
                        self.addons.hide_surfaces_except(&[id]);
                    } else {
                        self.addons.hide_surfaces_except(&[]);
                    }
                }
                _ => self.addons.hide_surfaces_except(&[]),
            }
        } else {
            let left = (self.sidebar_mode == SidebarMode::Addon)
                .then(|| self.addons.active.clone())
                .flatten();
            let visible: Vec<_> = [
                left.as_deref(),
                self.settings.selected_right_addon.as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect();
            self.addons.hide_surfaces_except(&visible);
        }
    }

    pub(super) fn mobile_layout(&mut self, root: &mut egui::Ui, opened_find: bool) {
        let ctx = root.ctx().clone();
        if self.addons.take_manager_request() {
            self.select_mobile_panel(MobilePanel::Manager, &ctx);
        }
        if (!self.panels && !self.mobile.was_compact) || self.mobile.panel.is_none() {
            let panel = if self.sidebar_mode == SidebarMode::Settings {
                MobilePanel::Settings
            } else {
                self.mobile
                    .panel
                    .clone()
                    .filter(|panel| *panel != MobilePanel::Settings)
                    .unwrap_or_else(|| self.default_mobile_panel())
            };
            self.select_mobile_panel(panel, &ctx);
        }
        self.mobile.was_compact = true;
        let addons = self.addons.panel_entries();
        if self.panels
            && let Some(id) = self.addons.take_assistant_reveal()
            && addons
                .iter()
                .any(|entry| entry.0 == id && entry.2 == Panel::Right)
        {
            self.select_mobile_panel(MobilePanel::RightAddon(id), &ctx);
        }
        if let Some(MobilePanel::LeftAddon(id) | MobilePanel::RightAddon(id)) = &self.mobile.panel
            && !addons.iter().any(|(available, _, _)| available == id)
        {
            self.select_mobile_panel(self.default_mobile_panel(), &ctx);
        }
        let panel = self.mobile.panel.clone().unwrap();
        let title = match &panel {
            MobilePanel::Editor => "Editor",
            MobilePanel::Explorer => "Explorer",
            MobilePanel::Search => "Search",
            MobilePanel::Git => "Source Control",
            MobilePanel::Terminal | MobilePanel::Logs | MobilePanel::Problems if self.panels => {
                "Bottom Panel"
            }
            MobilePanel::Terminal => "Terminal",
            MobilePanel::Logs => "Logs",
            MobilePanel::Problems => "Problems",
            MobilePanel::Manager => "Addon Manager",
            MobilePanel::Settings => "Settings",
            MobilePanel::Harness => "IA Harness",
            MobilePanel::LeftAddon(id) | MobilePanel::RightAddon(id) => addons
                .iter()
                .find(|(available, _, _)| available == id)
                .map(|(_, name, _)| name.as_str())
                .unwrap_or("Addon"),
        };
        if self.panels && !is_compact(ctx.viewport_rect().width()) {
            self.toolbar(root);
            self.panels_header(root, title);
        } else {
            egui::Panel::top("mobile_header")
                .exact_size(52.0)
                .frame(
                    egui::Frame::new()
                        .fill(theme::colors(root).chrome)
                        .inner_margin(4),
                )
                .show(root, |ui| {
                    ui.spacing_mut().interact_size = egui::vec2(44.0, 44.0);
                    ui.horizontal_centered(|ui| {
                        if !self.panels
                            && ui
                                .add_sized(
                                    [76.0, 44.0],
                                    focus_addon_support::ui_theme::control_button(
                                        egui::RichText::new("☰ Panels").size(14.0),
                                    ),
                                )
                                .clicked()
                        {
                            self.mobile.drawer_open = true;
                            if let Some(id) = ctx.memory(|memory| memory.focused()) {
                                ctx.memory_mut(|memory| memory.surrender_focus(id));
                            }
                        }
                        let title_width = (ui.available_width() - 108.0).max(1.0);
                        ui.add_sized(
                            [title_width, 44.0],
                            egui::Label::new(egui::RichText::new(title).strong()).truncate(),
                        );
                        if ui
                            .add_enabled(
                                self.text_document_active(),
                                focus_addon_support::ui_theme::control_button("Save")
                                    .min_size(egui::vec2(48.0, 44.0)),
                            )
                            .clicked()
                        {
                            self.save_file();
                        }
                        theme::menu_button(ui, "More", |ui| {
                            ui.set_max_width((ctx.viewport_rect().width() - 32.0).min(300.0));
                            if ui.add(crate::ui_theme::menu_item("Workspace…")).clicked() {
                                self.choose_workspace(&ctx);
                                ui.close();
                            }
                            ui.vertical(|ui| self.toolbar_actions(ui));
                        });
                    });
                });
        }
        self.status_bar(root);
        if self.panels {
            self.panels_rail(root, &addons);
            self.panels_outline(root);
        }
        // Header actions can change the selected panel, so use the current value.
        let panel = self.mobile.panel.clone().unwrap();
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::colors(root).editor)
                    .inner_margin(0),
            )
            .show(root, |ui| {
                ui.add_enabled_ui(!self.mobile.drawer_open, |ui| match panel {
                    MobilePanel::Editor => self.document_content(ui, opened_find, false),
                    MobilePanel::Explorer | MobilePanel::Search | MobilePanel::Settings => {
                        self.sidebar_content(ui)
                    }
                    MobilePanel::Git if self.panels && self.git_ui.diff_active() => {
                        egui::Frame::new().inner_margin(8).show(ui, |ui| {
                            if ui.button("← Changes").clicked() {
                                self.git_ui.dismiss_diff();
                            }
                            if self.git_ui.diff_active() {
                                self.git_ui.show_diff(ui);
                            } else {
                                self.sidebar_content(ui);
                            }
                        });
                    }
                    MobilePanel::Git => {
                        egui::Frame::new().inner_margin(8).show(ui, |ui| {
                            self.sidebar_content(ui);
                            self.handle_review_request();
                        });
                    }
                    MobilePanel::Manager => {
                        egui::Frame::new().inner_margin(8).show(ui, |ui| {
                            if self.addons.manager_has_detail() {
                                if ui
                                    .add_sized(
                                        [ui.available_width(), 44.0],
                                        focus_addon_support::ui_theme::control_button(
                                            "← Back to addons",
                                        ),
                                    )
                                    .clicked()
                                {
                                    self.addons.dismiss_manager_detail();
                                }
                                self.addon_manager_central(ui);
                            } else {
                                self.addons
                                    .manager_sidebar(ui, &mut self.settings.addon_enabled);
                            }
                        });
                    }
                    MobilePanel::LeftAddon(id) => {
                        if self.panels {
                            self.select_left_panel(&id, &ctx);
                        }
                        self.single_left_addon(ui);
                    }
                    MobilePanel::Harness => match self.harness_panel(&addons) {
                        Some((id, Panel::Right)) => self.addons.right_content(ui, id),
                        Some((id, Panel::Left)) => {
                            self.select_left_panel(id, &ctx);
                            self.single_left_addon(ui);
                        }
                        _ => {
                            ui.label("Choose and enable a workspace IA Harness in Addon Manager.");
                            if ui.button("Open Addon Manager").clicked() {
                                self.select_mobile_panel(MobilePanel::Manager, &ctx);
                            }
                        }
                    },
                    MobilePanel::RightAddon(id) => {
                        egui::Frame::new()
                            .inner_margin(8)
                            .show(ui, |ui| self.addons.right_content(ui, &id));
                    }
                    MobilePanel::Terminal | MobilePanel::Logs | MobilePanel::Problems => {
                        let cwd = self.settings.workspace.clone();
                        let runtime = self.dev_container.runtime().cloned();
                        let mut frame = egui::Frame::new().inner_margin(8).begin(ui);
                        if let Some(background) = self.shell_content(
                            &mut frame.content_ui,
                            cwd.as_deref(),
                            runtime.as_ref(),
                        ) {
                            frame.frame.fill = background;
                        }
                        frame.end(ui);
                        self.mobile.panel = Some(match self.bottom_tab {
                            Tab::Terminal => MobilePanel::Terminal,
                            Tab::Logs => MobilePanel::Logs,
                            Tab::Problems => MobilePanel::Problems,
                        });
                    }
                });
            });
        self.mobile_drawer(&ctx, &addons);
    }

    fn single_left_addon(&mut self, ui: &mut egui::Ui) {
        egui::Frame::new().inner_margin(8).show(ui, |ui| {
            if self.addons.detail {
                if ui
                    .add_sized(
                        [ui.available_width(), 44.0],
                        theme::control_button("← Back to addon"),
                    )
                    .clicked()
                {
                    self.addons.detail = false;
                }
                self.addons.central_content(ui, false);
            } else {
                self.addons.sidebar(ui);
            }
        });
    }

    fn panels_header(&mut self, root: &mut egui::Ui, title: &str) {
        egui::Panel::top("panels_header")
            .exact_size(32.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::colors(root).chrome)
                    .inner_margin(4),
            )
            .show(root, |ui| {
                ui.strong(title);
            });
    }

    pub(super) fn panel_file_status(&mut self, ui: &mut egui::Ui) {
        let git = self
            .active_file
            .as_deref()
            .and_then(|path| self.git_ui.explorer_decoration(path));
        ui.horizontal_wrapped(|ui| {
            self.outline_toggle(ui);
            ui.label(if self.dirty {
                "Unsaved changes"
            } else {
                "Saved"
            });
            if let Some(git) = git {
                ui.label(format!("Git · {}{}", git.description, git.scope()));
            }
        });
    }

    pub(super) fn outline_toggle(&mut self, ui: &mut egui::Ui) {
        let open = self
            .mobile
            .outline_open
            .unwrap_or(!is_compact(ui.ctx().viewport_rect().width()));
        if ui
            .button(if open { "Hide outline" } else { "Show outline" })
            .clicked()
        {
            self.mobile.outline_open = Some(!open);
        }
    }

    fn panels_outline(&mut self, root: &mut egui::Ui) {
        if self.mobile.panel != Some(MobilePanel::Editor) || !self.text_document_active() {
            return;
        }
        let compact = is_compact(root.ctx().viewport_rect().width());
        if !self.mobile.outline_open.unwrap_or(!compact) {
            return;
        }
        let panel = if compact {
            egui::Panel::top("panels_compact_outline").exact_size(108.0)
        } else {
            egui::Panel::right("panels_outline").exact_size(240.0)
        };
        panel
            .frame(
                egui::Frame::new()
                    .fill(theme::colors(root).chrome)
                    .inner_margin(8),
            )
            .show(root, |ui| {
                ui.strong("File outline");
                self.explorer_outline(ui);
            });
    }

    fn panels_rail(&mut self, root: &mut egui::Ui, addons: &[AddonPanel]) {
        use theme::Icon;
        let width = theme::metrics(root).activity_width;
        let ctx = root.ctx().clone();
        let bottom = match self.bottom_tab {
            Tab::Terminal => MobilePanel::Terminal,
            Tab::Logs => MobilePanel::Logs,
            Tab::Problems => MobilePanel::Problems,
        };
        let entries = [
            (MobilePanel::Editor, Icon::Source, "Editor"),
            (MobilePanel::Explorer, Icon::Folder, "Explorer"),
            (MobilePanel::Search, Icon::Search, "Search"),
            (MobilePanel::Git, Icon::Git, "Source Control"),
            (bottom, Icon::Terminal, "Bottom Panel"),
            (MobilePanel::Harness, Icon::Spark, "IA Harness"),
            (
                MobilePanel::Manager,
                Icon::Addons,
                if self.addons.has_updates() {
                    "Addon Manager · Updates available"
                } else {
                    "Addon Manager"
                },
            ),
            (MobilePanel::Settings, Icon::Settings, "Settings"),
        ];
        let mut chosen = None;
        let mut buttons = Vec::new();
        egui::Panel::left("panels_rail")
            .exact_size(width)
            .frame(egui::Frame::new().fill(theme::colors(root).activity))
            .show(root, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical()
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (panel, icon, title) in entries {
                            let selected = self.mobile.panel.as_ref() == Some(&panel);
                            let response = theme::nav_button(ui, icon, selected, title);
                            if response.clicked() {
                                chosen = Some(panel);
                            }
                            buttons.push((selected, response));
                        }
                        for (id, name, side) in addons {
                            let panel = match side {
                                Panel::Left => MobilePanel::LeftAddon(id.clone()),
                                Panel::Right => MobilePanel::RightAddon(id.clone()),
                                Panel::None => continue,
                            };
                            let selected = self.mobile.panel.as_ref() == Some(&panel);
                            let response = self.addons.rail_button(ui, id, name, selected);
                            if response.clicked() {
                                chosen = Some(panel);
                            }
                            buttons.push((selected, response));
                        }
                    });
            });
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::ALT, egui::Key::M)) {
            let index = buttons
                .iter()
                .position(|(selected, _)| *selected)
                .unwrap_or(0);
            buttons[index].1.request_focus();
            buttons[index].1.scroll_to_me(None);
        } else if let Some(index) = buttons.iter().position(|(_, button)| button.has_focus()) {
            let next = ctx.input_mut(|input| {
                if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                    Some((index + buttons.len() - 1) % buttons.len())
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                    Some((index + 1) % buttons.len())
                } else {
                    None
                }
            });
            if let Some(next) = next {
                ctx.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                buttons[next].1.request_focus();
                buttons[next].1.scroll_to_me(None);
            }
        }
        if let Some(panel) = chosen {
            if panel == MobilePanel::Editor {
                self.git_ui.dismiss_diff();
            }
            let focused = buttons
                .iter()
                .find(|(_, button)| button.has_focus())
                .map(|(_, button)| button.id);
            self.select_mobile_panel(panel, &ctx);
            if let Some(id) = focused {
                ctx.memory_mut(|memory| memory.request_focus(id));
            }
        }
    }

    pub(super) fn mobile_drawer(
        &mut self,
        ctx: &egui::Context,
        addons: &[(String, String, focus_addon_sdk::Panel)],
    ) {
        if !self.mobile.drawer_open {
            return;
        }
        let mut chosen = None;
        let mut close = false;
        let width = (ctx.viewport_rect().width() - 44.0).clamp(200.0, 320.0);
        let id = egui::Id::new("mobile_panel_drawer");
        let response = egui::Modal::new(id)
            .area(
                egui::Modal::default_area(id)
                    .anchor(egui::Align2::LEFT_TOP, egui::Vec2::ZERO)
                    .fade_in(false),
            )
            .frame(
                egui::Frame::new()
                    .fill(theme::current(ctx).colors.panel)
                    .inner_margin(12),
            )
            .show(ctx, |ui| {
                ui.set_width(width - 24.0);
                ui.set_height((ctx.viewport_rect().height() - 24.0).max(44.0));
                ui.spacing_mut().interact_size.y = 44.0;
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [width - 76.0, 44.0],
                        egui::Label::new(egui::RichText::new("Panels").strong()),
                    );
                    close = ui
                        .add_sized(
                            [44.0, 44.0],
                            focus_addon_support::ui_theme::control_button("×"),
                        )
                        .clicked();
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height((ctx.viewport_rect().height() - 88.0).max(44.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut entries = vec![
                            (MobilePanel::Editor, "Editor".to_owned()),
                            (MobilePanel::Explorer, "Explorer".to_owned()),
                            (MobilePanel::Search, "Search".to_owned()),
                            (MobilePanel::Git, "Source Control".to_owned()),
                            (MobilePanel::Terminal, "Terminal".to_owned()),
                            (MobilePanel::Logs, "Logs".to_owned()),
                            (MobilePanel::Problems, "Problems".to_owned()),
                            (
                                MobilePanel::Manager,
                                if self.addons.has_updates() {
                                    "Addon Manager •"
                                } else {
                                    "Addon Manager"
                                }
                                .to_owned(),
                            ),
                            (MobilePanel::Settings, "Settings".to_owned()),
                        ];
                        entries.extend(addons.iter().map(|(id, name, side)| {
                            (
                                if *side == focus_addon_sdk::Panel::Left {
                                    MobilePanel::LeftAddon(id.clone())
                                } else {
                                    MobilePanel::RightAddon(id.clone())
                                },
                                name.clone(),
                            )
                        }));
                        for (panel, name) in entries {
                            let selected = self.mobile.panel.as_ref() == Some(&panel);
                            let response = match &panel {
                                MobilePanel::LeftAddon(id) | MobilePanel::RightAddon(id) => {
                                    ui.scope(|ui| {
                                        ui.style_mut().spacing.interact_size =
                                            egui::vec2(ui.available_width(), 44.0);
                                        self.addons.panel_button(ui, id, name, selected)
                                    })
                                    .inner
                                }
                                _ => ui.add_sized(
                                    [ui.available_width(), 44.0],
                                    focus_addon_support::ui_theme::control_button(
                                        egui::RichText::new(name).size(14.0),
                                    )
                                    .selected(selected),
                                ),
                            };
                            if response.clicked() {
                                chosen = Some(panel);
                            }
                        }
                    });
            });
        if let Some(panel) = chosen {
            self.select_mobile_panel(panel, ctx);
        }
        if close || response.should_close() {
            self.mobile.drawer_open = false;
        }
    }
}
