//! Native language UI, shared by all language addons.
use super::EditorApp;
use crate::{
    lsp::{self, NavigationAction},
    ui_theme as theme,
};
use eframe::egui::{
    self,
    text::{CCursor, CCursorRange},
};

const NAVIGATION_ACTIONS: [(NavigationAction, egui::Modifiers, &str); 3] = [
    (NavigationAction::Definition, egui::Modifiers::NONE, "F12"),
    (
        NavigationAction::References,
        egui::Modifiers::SHIFT,
        "Shift+F12",
    ),
    (
        NavigationAction::TypeDefinition,
        egui::Modifiers::CTRL,
        "Ctrl+F12",
    ),
];

impl EditorApp {
    pub(super) fn apply_language_changes(&mut self, ctx: &egui::Context) {
        let changes = self
            .addons
            .language
            .as_mut()
            .map(|p| std::mem::take(&mut p.changes))
            .unwrap_or_default();
        for edit in changes {
            let active = self
                .active_file
                .as_ref()
                .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()));
            if active.as_ref() != Some(&edit.path) || self.buffer != *edit.before {
                self.status = "Language edit discarded because the document changed".into();
                continue;
            }
            if self.buffer == edit.after {
                continue;
            }
            let before_cursor = self.source_cursor(ctx).unwrap_or_default();
            self.clear_columns();
            let before = std::mem::replace(&mut self.buffer, edit.after);
            let cursor = edit.cursor.min(self.buffer.chars().count());
            let range = CCursorRange::one(CCursor::new(cursor));
            self.record_source_edit(ctx.input(|i| i.time), before, before_cursor, None, range);
            self.set_source_cursor(ctx, range);
            self.pending_editor_cursor = Some(cursor);
            self.mark_modified();
            ctx.request_repaint();
        }
    }

    pub(super) fn language_keys(&mut self, ctx: &egui::Context) {
        if !ctx.memory(|m| m.has_focus(self.editor_id())) {
            return;
        }
        if self.columns.is_some() {
            return;
        }
        if ctx.input(|input| input.key_pressed(egui::Key::F12)) && self.has_language_navigation() {
            let action = ctx.input_mut(|input| {
                let mut action = None;
                input.events.retain(|event| {
                    if let egui::Event::Key {
                        key: egui::Key::F12,
                        pressed: true,
                        repeat,
                        modifiers,
                        ..
                    } = event
                        && let Some((command, _, _)) = NAVIGATION_ACTIONS
                            .iter()
                            .find(|(_, binding, _)| modifiers.matches_exact(*binding))
                    {
                        if !repeat {
                            action = Some(*command);
                        }
                        return false;
                    }
                    true
                });
                action
            });
            if let Some(action) = action {
                self.request_language_navigation(ctx, action);
            }
        }
        let Some(provider) = &mut self.addons.language else {
            return;
        };
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::Space)) {
            provider.complete();
        }
        if !provider.completions.is_empty() {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                provider.dismiss_completion();
            } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown))
            {
                provider.selected = (provider.selected + 1) % provider.completions.len();
                provider.reveal_completion = true;
            } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
                provider.selected = (provider.selected + provider.completions.len() - 1)
                    % provider.completions.len();
                provider.reveal_completion = true;
            } else if ctx.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                    || i.consume_key(egui::Modifiers::NONE, egui::Key::Tab)
            }) {
                provider.accept_completion(provider.selected);
            }
        }
        self.addons.flush_language();
        self.apply_language_changes(ctx);
    }

    pub(super) fn language_context_menu(&mut self, response: &egui::Response) {
        response.context_menu(|ui| {
            if self.has_language_navigation() {
                for (action, _, shortcut) in NAVIGATION_ACTIONS {
                    let unavailable = self.language_navigation_unavailable(action);
                    let response = ui.add_enabled(
                        unavailable.is_none(),
                        theme::menu_item(action.label()).shortcut_text(shortcut),
                    );
                    if let Some(reason) = unavailable {
                        response.on_disabled_hover_text(reason);
                    } else if response.clicked() {
                        self.request_language_navigation(ui.ctx(), action);
                        ui.close();
                    }
                }
                ui.separator();
            }
            if ui
                .add(crate::ui_theme::menu_item("Format Document"))
                .clicked()
            {
                let config = self.indent_config();
                if let Some(provider) = &mut self.addons.language {
                    provider.format(config.tab_size, config.insert_spaces);
                }
                self.addons.flush_language();
                ui.close();
            }
            if let Some(path) = self.active_file.clone() {
                let providers = self.addons.language_providers(&path);
                if providers.len() > 1 {
                    ui.separator();
                    ui.label("Language provider");
                    for (id, name) in providers {
                        if ui
                            .add(
                                crate::ui_theme::menu_item(name).checked(
                                    self.addons
                                        .language
                                        .as_ref()
                                        .is_some_and(|provider| provider.addon == id),
                                ),
                            )
                            .clicked()
                        {
                            if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
                                self.settings.lsp.providers.insert(extension.into(), id);
                            }
                            self.navigation.client.restart = true;
                            ui.close();
                        }
                    }
                }
            }
        });
    }

    fn has_language_navigation(&self) -> bool {
        self.active_file.as_ref().is_some_and(|path| {
            matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("py" | "pyi")
            ) || !self.addons.language_providers(path).is_empty()
        })
    }

    fn language_navigation_unavailable(&self, action: NavigationAction) -> Option<&str> {
        match &self.addons.language {
            Some(provider) => provider.navigation_unavailable(action),
            None => {
                let status = &self.navigation.client.output.status;
                Some(if status.is_empty() {
                    "Language server is unavailable"
                } else {
                    status
                })
            }
        }
    }

    fn request_language_navigation(&mut self, ctx: &egui::Context, action: NavigationAction) {
        self.navigation.client.activate();
        self.update_navigation(ctx);
        if let Some(reason) = self.language_navigation_unavailable(action) {
            self.status = format!("{} · {reason}", action.label());
        } else if let Some(provider) = &mut self.addons.language {
            if let Err(reason) = provider.navigate(action) {
                self.status = format!("{} · {reason}", action.label());
            }
            self.addons.flush_language();
        }
        ctx.request_repaint();
    }

    pub(super) fn language_navigation_ui(&mut self, ctx: &egui::Context) {
        let Some(provider) = &mut self.addons.language else {
            return;
        };
        let Some(result) = &mut provider.navigation else {
            return;
        };
        let action = result.action;
        let mut jump = None;
        let mut close = true;
        match &mut result.locations {
            Err(error) => self.status = format!("{} · {error}", action.label()),
            Ok(locations) if locations.is_empty() => {
                self.status = format!("{} · No locations found", action.label());
            }
            Ok(locations) if locations.len() == 1 && action != NavigationAction::References => {
                jump = locations.pop();
            }
            Ok(locations) => {
                let mut selected = None;
                let modal =
                    egui::Modal::new(egui::Id::new("language_navigation")).show(ctx, |ui| {
                        ui.set_width((ctx.viewport_rect().width() - 48.0).clamp(120.0, 620.0));
                        ui.heading(action.label());
                        let row_height = ui.text_style_height(&egui::TextStyle::Body) + 8.0;
                        egui::ScrollArea::vertical()
                            .max_height(
                                (ctx.viewport_rect().height() - 130.0).clamp(row_height, 360.0),
                            )
                            .show_rows(ui, row_height, locations.len(), |ui, rows| {
                                for index in rows {
                                    let location = &locations[index];
                                    let path = self
                                        .settings
                                        .workspace
                                        .as_ref()
                                        .and_then(|root| location.path.strip_prefix(root).ok())
                                        .unwrap_or(&location.path);
                                    let label = format!(
                                        "{}:{}:{}",
                                        path.display(),
                                        u64::from(location.position.line) + 1,
                                        u64::from(location.position.character) + 1,
                                    );
                                    if ui
                                        .add(egui::Button::new(&label).truncate())
                                        .on_hover_text(&label)
                                        .clicked()
                                    {
                                        selected = Some(index);
                                    }
                                }
                            });
                        if ui.button("Close").clicked() {
                            ui.close();
                        }
                    });
                jump = selected.map(|index| locations.swap_remove(index));
                close = jump.is_some() || modal.should_close();
            }
        }
        if close {
            provider.navigation = None;
            if let Some(location) = jump {
                self.open_language_location(location);
            }
            ctx.request_repaint();
        }
    }

    fn open_language_location(&mut self, location: lsp::Location) {
        let path = self
            .open_files
            .iter()
            .find(|path| **path == location.path)
            .or_else(|| {
                self.open_files
                    .iter()
                    .find(|path| self.addons.matches_language_path(path, &location.path))
            })
            .cloned()
            .unwrap_or(location.path);
        if self.open_file(path) {
            self.pending_editor_cursor = lsp::protocol::offset(&self.buffer, location.position);
            if self.pending_editor_cursor.is_none() {
                self.status =
                    "Language server location is outside the current file contents".into();
            }
        }
    }

    pub(super) fn completion_ui(&mut self, ui: &egui::Ui, edit: &egui::text_edit::TextEditOutput) {
        let popup_id = self.editor_id().with("language_completions");
        let Some(provider) = &mut self.addons.language else {
            return;
        };
        if provider.completions.is_empty() {
            return;
        }
        // Button clicks must not dismiss the list before the Area processes them.
        if !edit.response.has_focus() && !ui.input(|i| i.pointer.any_pressed()) {
            provider.dismiss_completion();
            return;
        }
        let cursor = edit.cursor_range.map_or(0, |r| r.primary.index.0);
        let rect = edit
            .galley
            .pos_from_cursor(CCursor::new(cursor))
            .translate(edit.galley_pos.to_vec2());
        let mut accept = None;
        egui::Area::new(popup_id)
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_bottom())
            .constrain(true)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 8.0;
                    let mut scroll = egui::ScrollArea::vertical().max_height(240.0);
                    if std::mem::take(&mut provider.reveal_completion) {
                        scroll = scroll.vertical_scroll_offset(
                            (provider.selected as f32 - 4.0).max(0.0) * row_height,
                        );
                    }
                    scroll.show_rows(ui, row_height, provider.completions.len(), |ui, rows| {
                        for index in rows {
                            if ui
                                .add(
                                    egui::Button::selectable(
                                        index == provider.selected,
                                        &provider.completions[index].label,
                                    )
                                    .truncate(),
                                )
                                .clicked()
                            {
                                accept = Some(index);
                            }
                        }
                    });
                });
            });
        if let Some(index) = accept {
            provider.accept_completion(index);
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn paint_language_diagnostics(
        &self,
        ui: &egui::Ui,
        edit: &egui::text_edit::TextEditOutput,
        gutter: egui::Rect,
        clip: egui::Rect,
    ) {
        if edit.response.changed() {
            return;
        }
        let Some(provider) = self.addons.language.as_ref() else {
            return;
        };
        let diagnostics = provider.active_diagnostics(&self.buffer);
        let colors = theme::colors(ui);
        let rows = &edit.galley.rows;
        let y = edit.galley_pos.y;
        let visible_start = rows.partition_point(|row| row.max_y() + y < clip.top());
        let visible_end = rows.partition_point(|row| row.min_y() + y <= clip.bottom());
        let painter = ui.painter().with_clip_rect(clip);
        for (index, diagnostic) in diagnostics.iter().enumerate() {
            let Some((start, end)) = diagnostic.offsets else {
                continue;
            };
            let first = diagnostic.range.start.line as usize;
            let last = diagnostic.range.end.line as usize;
            let color = match diagnostic.severity {
                1 => colors.error,
                2 => colors.warning,
                3 => colors.accent,
                _ => colors.muted,
            };
            // Source text is unwrapped, so galley rows are document lines.
            for (line_index, row) in rows
                .iter()
                .enumerate()
                .take(visible_end.min(last + 1))
                .skip(first.max(visible_start))
            {
                let row = row.rect().translate(edit.galley_pos.to_vec2());
                if line_index == first {
                    ui.painter()
                        .with_clip_rect(gutter.intersect(ui.clip_rect()))
                        .circle_filled(egui::pos2(gutter.left() + 5.0, row.center().y), 3.0, color);
                }
                let left = if line_index == first {
                    edit.galley_pos.x + edit.galley.pos_from_cursor(CCursor::new(start)).left()
                } else {
                    row.left()
                };
                let right = if line_index == last {
                    if first != last && diagnostic.range.end.character == 0 {
                        continue;
                    }
                    edit.galley_pos.x + edit.galley.pos_from_cursor(CCursor::new(end)).left()
                } else {
                    row.right()
                };
                let line = egui::Rect::from_min_max(
                    egui::pos2(left, row.top()),
                    egui::pos2(right.max(left + 4.0), row.bottom()),
                )
                .intersect(clip);
                if line.is_positive() {
                    painter.line_segment(
                        [line.left_bottom(), line.right_bottom()],
                        egui::Stroke::new(1.0, color),
                    );
                    ui.interact(
                        line,
                        self.editor_id().with(("diagnostic", index, line_index)),
                        egui::Sense::hover(),
                    )
                    .on_hover_text(&diagnostic.message);
                }
            }
        }
    }

    pub(super) fn language_diagnostics(&self) -> impl Iterator<Item = &lsp::Diagnostic> {
        self.addons
            .language
            .as_ref()
            .into_iter()
            .flat_map(|p| p.diagnostics.values())
            .flatten()
    }

    pub(super) fn problems_ui(&mut self, ui: &mut egui::Ui) {
        ui.add(
            focus_addon_support::ui_theme::singleline(&mut self.navigation.problems_query)
                .hint_text("Filter problems"),
        );
        let query = self.navigation.problems_query.to_lowercase();
        let problems: Vec<&lsp::Diagnostic> = self
            .language_diagnostics()
            .filter(|d| {
                query.is_empty()
                    || d.message.to_lowercase().contains(&query)
                    || d.path.to_string_lossy().to_lowercase().contains(&query)
            })
            .collect();
        if problems.is_empty() {
            ui.label("No problems reported.");
        }
        let mut jump = None;
        let row_height = ui.text_style_height(&egui::TextStyle::Body) + 8.0;
        egui::ScrollArea::both().show_rows(ui, row_height, problems.len(), |ui, rows| {
            for index in rows {
                let d = &problems[index];
                let label = format!(
                    "{} {}:{}:{}  {}  [{}]",
                    match d.severity {
                        1 => "Error",
                        2 => "Warning",
                        3 => "Info",
                        _ => "Hint",
                    },
                    d.path
                        .strip_prefix(
                            self.settings
                                .workspace
                                .as_deref()
                                .unwrap_or(std::path::Path::new(""))
                        )
                        .unwrap_or(&d.path)
                        .display(),
                    d.range.start.line + 1,
                    d.range.start.character + 1,
                    d.message.replace('\n', " "),
                    d.source
                );
                let color = if d.severity == 1 {
                    theme::colors(ui).error
                } else {
                    theme::colors(ui).warning
                };
                if ui
                    .add(
                        focus_addon_support::ui_theme::control_button(
                            egui::RichText::new(label).color(color),
                        )
                        .frame(false)
                        .truncate(),
                    )
                    .on_hover_text(&d.message)
                    .clicked()
                {
                    jump = Some((d.path.clone(), d.range.start));
                }
            }
        });
        if let Some((path, position)) = jump {
            self.open_language_location(lsp::Location { path, position });
        }
    }
}

#[cfg(test)]
mod tests;
