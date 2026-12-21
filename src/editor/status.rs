//! Shared, bounded status presentation for desktop and compact viewports.
use super::{EditorApp, SidebarMode, logs::Tab, mobile};
use crate::{logging::session, ui_theme as theme};
use eframe::egui;

#[derive(Clone, Copy)]
enum Action {
    Git,
    Problems,
    Logs,
    Indentation,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Cursor,
    Message,
    Git,
    Problems,
    Other,
}

struct Item {
    priority: Priority,
    text: String,
    details: String,
    action: Option<Action>,
    max_width: f32,
}
impl Item {
    fn label(text: impl Into<String>) -> Self {
        Self {
            priority: Priority::Other,
            text: text.into(),
            details: String::new(),
            action: None,
            max_width: 260.0,
        }
    }
}

pub(super) fn cursor_position(text: &str, cursor: usize) -> (usize, usize) {
    let mut line = 1;
    let mut column = 1;
    for ch in text.chars().take(cursor) {
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

pub(super) fn indentation(text: &str) -> String {
    let (mut tabs, mut spaces, mut width) = (false, false, 0);
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let mut count = 0;
        for ch in line.chars().take_while(|ch| *ch == ' ' || *ch == '\t') {
            if ch == '\t' {
                tabs = true;
            } else {
                spaces = true;
                count += 1;
            }
        }
        if count > 0 {
            let (mut a, mut b) = (width, count);
            while b != 0 {
                (a, b) = (b, a % b);
            }
            width = a;
        }
    }
    match (tabs, spaces) {
        (true, true) => "Mixed indentation".into(),
        (true, false) => "Tabs".into(),
        (false, true) => format!("Spaces: {width}"),
        _ => "Indentation: unknown".into(),
    }
}

impl EditorApp {
    fn status_items(&self, ctx: &egui::Context) -> Vec<Item> {
        let (git, git_details) = self.git_ui.status_summary();
        let (errors, warnings) =
            self.language_diagnostics()
                .fold((0usize, 0usize), |(errors, warnings), d| match d.severity {
                    1 => (errors + 1, warnings),
                    2 => (errors, warnings + 1),
                    _ => (errors, warnings),
                });
        let mut items = vec![
            Item {
                priority: Priority::Git,
                text: git,
                details: git_details,
                action: Some(Action::Git),
                max_width: 240.0,
            },
            Item {
                priority: Priority::Problems,
                text: format!("Problems: {errors} errors, {warnings} warnings"),
                details: "Language diagnostics across all files. Click to open Problems.".into(),
                action: Some(Action::Problems),
                max_width: 260.0,
            },
        ];
        if self.active_file.as_ref().is_some_and(|path| {
            matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("py" | "pyi")
            )
        }) {
            let output = &self.navigation.client.output;
            let state = match output.server {
                crate::lsp::ServerState::Starting => "Initializing",
                crate::lsp::ServerState::Ready => "Ready",
                crate::lsp::ServerState::Failed => "Failed",
                crate::lsp::ServerState::Unavailable => "Unavailable",
            };
            let mut item = Item::label(format!("Python LSP · {state}"));
            item.details = output.status.clone();
            items.push(item);
        }
        if let Some(message) = self.updates.summary() {
            items.push(Item::label(message));
        }
        if let Some(path) = self
            .active_file
            .as_deref()
            .filter(|path| !self.is_image_tab(path))
        {
            let cursor = self
                .pending_editor_cursor
                .or_else(|| {
                    egui::TextEdit::load_state(ctx, self.editor_id())
                        .and_then(|state| state.cursor.char_range())
                        .map(|range| range.primary.index.0)
                })
                .unwrap_or(0);
            let (line, column) = cursor_position(&self.buffer, cursor);
            items.push(Item {
                priority: Priority::Cursor,
                ..Item::label(format!("Ln {line}, Col {column}"))
            });
            let config = self.cached_indent_config();
            let mut indent = Item::label(format!(
                "{}: {} · Tab: {}",
                if config.insert_spaces {
                    "Spaces"
                } else {
                    "Tabs"
                },
                config.indent_size,
                config.tab_size
            ));
            indent.details = self.indent_details();
            indent.action = Some(Action::Indentation);
            items.push(indent);
            items.push(Item::label("UTF-8"));
            items.push(Item::label(
                crate::syntax::language(
                    path.extension().and_then(|ext| ext.to_str()).unwrap_or(""),
                )
                .0,
            ));
        }
        items.push(Item {
            priority: Priority::Message,
            ..Item::label(if self.has_unsaved_changes() {
                format!("Unsaved changes · {}", self.status)
            } else {
                self.status.clone()
            })
        });
        items
    }

    fn status_action(&mut self, action: Action, ctx: &egui::Context, compact: bool) {
        match action {
            Action::Git => {
                if compact || self.panels {
                    self.select_mobile_panel(mobile::MobilePanel::Git, ctx);
                } else {
                    self.sidebar_mode = SidebarMode::Git;
                }
            }
            Action::Problems => {
                if compact {
                    self.select_mobile_panel(mobile::MobilePanel::Problems, ctx);
                } else {
                    self.bottom_tab = Tab::Problems;
                }
            }
            Action::Indentation => self.open_indentation_settings(ctx),
            Action::Logs => {
                self.logs.show_diagnostics();
                self.bottom_tab = Tab::Logs;
                if compact || self.panels {
                    self.select_mobile_panel(mobile::MobilePanel::Logs, ctx);
                }
            }
        }
    }

    pub(super) fn status_bar(&mut self, root: &mut egui::Ui) {
        let ctx = root.ctx().clone();
        let compact = mobile::is_compact(ctx.viewport_rect().width());
        let colors = theme::colors(root);
        let items = self.status_items(&ctx);
        let mut action = None;
        egui::Panel::bottom("status_bar")
            .exact_size(theme::metrics(root).status_height)
            .frame(
                egui::Frame::new()
                    .fill(colors.accent)
                    .inner_margin(egui::Margin::symmetric(8, 2)),
            )
            .show(root, |ui| {
                // The global controls are taller than this compact bar. Keep the
                // overflow menu inside it so the panel reserves its full height.
                ui.spacing_mut().interact_size.y = ui.available_height();
                ui.spacing_mut().button_padding.y = 2.0;
                ui.horizontal_centered(|ui| {
                    let spacing = ui.spacing().item_spacing.x;
                    // Reserve overflow access, then fit segments and truncate long messages.
                    let mut remaining = (ui.available_width() - 56.0 - spacing).max(0.0);
                    let mut widths = vec![None; items.len()];
                    let mut priority: Vec<usize> = (0..items.len()).collect();
                    priority.sort_by_key(|&i| items[i].priority);
                    for i in priority {
                        let width = ui
                            .painter()
                            .layout_no_wrap(
                                items[i].text.clone(),
                                egui::TextStyle::Small.resolve(ui.style()),
                                colors.on_accent,
                            )
                            .size()
                            .x
                            .min(items[i].max_width);
                        let width = if items[i].priority == Priority::Message
                            && remaining >= 48.0 + spacing
                        {
                            width.min(remaining - spacing)
                        } else {
                            width
                        };
                        if width + spacing <= remaining {
                            widths[i] = Some(width);
                            remaining -= width + spacing;
                        }
                    }
                    let mut right_group = false;
                    for (item, width) in items.iter().zip(widths) {
                        if !right_group
                            && !matches!(item.priority, Priority::Git | Priority::Problems)
                        {
                            right_group = true;
                            ui.add_space(remaining);
                        }
                        let Some(width) = width else {
                            continue;
                        };
                        let mut label = egui::Label::new(
                            egui::RichText::new(&item.text)
                                .small()
                                .color(colors.on_accent),
                        )
                        .truncate();
                        if item.action.is_some() {
                            label = label.sense(egui::Sense::click());
                        }
                        let response = ui
                            .add_sized([width, ui.available_height()], label)
                            .on_hover_text(format!("{}\n{}", item.text, item.details));
                        if response.clicked() {
                            action = item.action;
                        }
                    }
                    ui.menu_button(
                        egui::RichText::new("More").small().color(colors.on_accent),
                        |ui| {
                            ui.set_max_width(
                                (ctx.viewport_rect().width() - 32.0).clamp(120.0, 420.0),
                            );
                            if compact {
                                ui.spacing_mut().interact_size.y = 44.0;
                            }
                            egui::ScrollArea::vertical()
                                .max_height((ctx.viewport_rect().height() - 80.0).max(44.0))
                                .show(ui, |ui| {
                                    for item in &items {
                                        if let Some(selected) = item.action {
                                            if ui
                                                .add(crate::ui_theme::menu_item(&item.text).wrap())
                                                .on_hover_text(&item.details)
                                                .clicked()
                                            {
                                                action = Some(selected);
                                                ui.close();
                                            }
                                        } else {
                                            ui.add(egui::Label::new(&item.text).wrap())
                                                .on_hover_text(&item.details);
                                        }
                                    }
                                    let (errors, warnings) = session::diagnostic_counts();
                                    if ui
                                        .add(
                                            theme::menu_item(format!(
                                                "Logs: {errors} errors, {warnings} warnings"
                                            ))
                                            .wrap(),
                                        )
                                        .on_hover_text(
                                            "Retained application logs for this session.",
                                        )
                                        .clicked()
                                    {
                                        action = Some(Action::Logs);
                                        ui.close();
                                    }
                                    ui.separator();
                                    ui.label(format!(
                                        "{} open files · v{}",
                                        self.open_files.len(),
                                        crate::display_version()
                                    ));
                                });
                        },
                    );
                });
            });
        if let Some(action) = action {
            self.status_action(action, &ctx, compact);
        }
    }
}

#[cfg(test)]
mod tests;
