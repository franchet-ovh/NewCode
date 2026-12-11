//! PTY view rendering, resizing, and focused terminal keyboard input.

use super::{EditorApp, terminal_input};
use crate::{
    terminal::Terminal,
    ui_theme::{self as theme, Icon},
};
use eframe::egui;
use std::path::Path;

pub(super) fn terminal_color_scheme(ctx: &egui::Context) -> egui_tty::ColorScheme {
    let colors = theme::palette(ctx);
    egui_tty::ColorScheme::Custom {
        foreground: colors.terminal_text,
        background: colors.terminal,
        cursor: colors.accent,
        light_palette: ctx.theme() == egui::Theme::Light,
    }
}

impl EditorApp {
    pub(super) fn poll_terminals(&mut self, ctx: &egui::Context) {
        let scheme = terminal_color_scheme(ctx);
        let active = self.active_terminal;
        let mut index = 0;
        let mut survivors_before_active = 0;
        self.terminals.retain_mut(|session| {
            let keep = match session {
                Ok(terminal) => {
                    terminal.view.set_color_scheme(scheme);
                    terminal.poll();
                    !terminal.view.has_exited()
                }
                Err(_) => true,
            };
            if index < active && keep {
                survivors_before_active += 1;
            } else if index == active && !keep {
                terminal_input::release_focus(ctx);
            }
            index += 1;
            keep
        });
        // This position holds the active session or its next surviving neighbor.
        self.active_terminal = survivors_before_active.min(self.terminals.len().saturating_sub(1));
    }

    fn terminal_ui(&mut self, ui: &mut egui::Ui) -> Option<egui::Color32> {
        if let Some(error) = &self.new_terminal_error {
            ui.colored_label(theme::colors(ui).error, error);
        }
        let session = self.terminals.get_mut(self.active_terminal);
        if let Some(Ok(terminal)) = session {
            let style = egui_tty::TerminalStyle {
                font: crate::terminal_fonts::font_id(),
                scheme: terminal_color_scheme(ui.ctx()),
                ..egui_tty::TerminalStyle::from_visuals(ui.visuals())
            };
            let id = terminal_input::terminal_id();
            let (response, background) = ui
                .scope_builder(egui::UiBuilder::new().id(terminal.widget_id), |ui| {
                    terminal.view.ui_with_background(ui, &style)
                })
                .inner;
            ui.ctx().data_mut(|data| {
                data.insert_temp(id.with("widget"), response.id);
                data.insert_temp(id.with("rect"), response.interact_rect);
            });
            if response.has_focus() {
                // The widget has encoded these; do not let another panel handle them again.
                ui.input_mut(|input| {
                    input.events.retain(|event| {
                        !matches!(
                            event,
                            egui::Event::Key { .. }
                                | egui::Event::Text(_)
                                | egui::Event::Copy
                                | egui::Event::Cut
                                | egui::Event::Paste(_)
                                | egui::Event::Ime(_)
                        )
                    })
                });
            }
            background
        } else {
            if let Some(Err(error)) = session {
                ui.colored_label(theme::colors(ui).error, error);
            } else {
                ui.label("No active terminals");
            }
            None
        }
    }
    pub(super) fn spawn_terminal(
        ctx: &egui::Context,
        command: &str,
        cwd: Option<&Path>,
        runtime: Option<&crate::dev_container::Runtime>,
    ) -> Result<Terminal, String> {
        let result = if let Some(path) = cwd.filter(|path| runtime.is_none() && !path.is_dir()) {
            // portable-pty otherwise falls back to the home directory.
            Err(format!("Workspace is not a directory: {}", path.display()))
        } else {
            Terminal::spawn_with_runtime(command, cwd, runtime, ctx.clone())
        };
        result.map_err(|error| {
            log::warn!("Terminal startup failed");
            format!("Terminal failed to start: {error}")
        })
    }

    fn select_terminal(&mut self, ctx: &egui::Context, session: usize) {
        if self.active_terminal != session {
            terminal_input::release_focus(ctx);
            self.active_terminal = session;
            self.new_terminal_error = None;
        }
    }

    pub(super) fn new_terminal(
        &mut self,
        ctx: &egui::Context,
        cwd: Option<&Path>,
        runtime: Option<&crate::dev_container::Runtime>,
    ) {
        match Self::spawn_terminal(ctx, "", cwd, runtime) {
            Ok(terminal) => {
                let session = self.terminals.len();
                self.terminals.push(Ok(terminal));
                self.select_terminal(ctx, session);
                self.new_terminal_error = None;
            }
            Err(error) => self.new_terminal_error = Some(error),
        }
    }

    pub(super) fn restart_terminal(
        &mut self,
        ctx: &egui::Context,
        cwd: Option<&Path>,
        runtime: Option<&crate::dev_container::Runtime>,
    ) {
        terminal_input::release_focus(ctx);
        let command = if self.terminals.is_empty() {
            String::new()
        } else {
            self.terminals
                .remove(self.active_terminal)
                .map(|terminal| terminal.command.clone())
                .unwrap_or_default()
        };
        let terminal = Self::spawn_terminal(ctx, &command, cwd, runtime);
        self.terminals.insert(self.active_terminal, terminal);
        self.new_terminal_error = None;
    }

    pub(super) fn reset_terminals(
        &mut self,
        ctx: &egui::Context,
        cwd: Option<&Path>,
        runtime: Option<&crate::dev_container::Runtime>,
    ) {
        self.terminals.clear();
        self.active_terminal = 0;
        self.restart_terminal(ctx, cwd, runtime);
    }

    pub(super) fn shell_panel(
        &mut self,
        root: &mut egui::Ui,
        cwd: Option<&Path>,
        runtime: Option<&crate::dev_container::Runtime>,
    ) {
        let top_height = self.settings.top_height;
        let colors = theme::colors(root);
        // Reserve the fill below the panel contents before the widget polls for output.
        let background_shape = root.painter().add(egui::Shape::Noop);
        let top_response = egui::Panel::bottom("top_terminal")
            .frame(
                egui::Frame::new()
                    .stroke(egui::Stroke::new(1.0, colors.border_strong))
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .resizable(true)
            .default_size(top_height)
            .min_size(80.0)
            .show(root, |ui| self.shell_content(ui, cwd, runtime));
        root.painter().set(
            background_shape,
            egui::Shape::rect_filled(
                top_response.response.rect,
                0.0,
                top_response.inner.unwrap_or(colors.terminal),
            ),
        );
        self.settings.top_height = top_response.response.rect.height().max(80.0);
    }

    pub(super) fn shell_content(
        &mut self,
        ui: &mut egui::Ui,
        cwd: Option<&Path>,
        runtime: Option<&crate::dev_container::Runtime>,
    ) -> Option<egui::Color32> {
        let context = ui.ctx().clone();
        let ctx = &context;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.bottom_tab, super::logs::Tab::Terminal, "Terminal");
            ui.selectable_value(&mut self.bottom_tab, super::logs::Tab::Logs, "Logs");
            let count = self
                .addons
                .language
                .as_ref()
                .map_or(0, |p| p.diagnostics.values().map(Vec::len).sum::<usize>());
            ui.selectable_value(
                &mut self.bottom_tab,
                super::logs::Tab::Problems,
                format!("Problems ({count})"),
            );
            if self.bottom_tab == super::logs::Tab::Terminal {
                if !self.terminals.is_empty() {
                    let mut selected = self.active_terminal;
                    egui::ComboBox::from_id_salt("terminal_sessions")
                        .selected_text(format!("Terminal {}", selected + 1))
                        .width(84.0)
                        .show_ui(ui, |ui| {
                            for session in 0..self.terminals.len() {
                                ui.selectable_value(
                                    &mut selected,
                                    session,
                                    format!("Terminal {}", session + 1),
                                );
                            }
                        });
                    self.select_terminal(ctx, selected);
                }
                if ui.button("New terminal").clicked() {
                    self.new_terminal(ctx, cwd, runtime);
                }
                if theme::action_button(
                    ui,
                    Icon::Refresh,
                    "",
                    focus_addon_sdk::ButtonRole::Secondary,
                )
                .on_hover_text("Restart terminal")
                .clicked()
                {
                    self.restart_terminal(ctx, cwd, runtime);
                }
            }
        });
        ui.separator();
        if self.bottom_tab == super::logs::Tab::Terminal {
            self.terminal_ui(ui)
        } else {
            terminal_input::release_focus(ctx);
            if self.bottom_tab == super::logs::Tab::Problems {
                self.problems_ui(ui);
            } else {
                self.logs.ui(ui);
            }
            None
        }
    }
}
