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
            if active.as_ref() != Some(&edit.path) || self.buffer != &*edit.before {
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
            for line_index in first.max(visible_start)..visible_end.min(last + 1) {
                let row = rows[line_index].rect().translate(edit.galley_pos.to_vec2());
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
mod tests {
    use super::*;
    use focus_addon_sdk::{Context, language::Start};
    use serde_json::json;
    use std::{fs, path::Path, sync::Arc};
    fn fixture() -> (tempfile::TempDir, EditorApp, egui::Context) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap().join("a.py");
        fs::write(&path, "pr").unwrap();
        let mut app = super::super::tests::test_app();
        app.active_file = Some(path.clone());
        app.open_files = vec![path.clone()];
        app.buffer = "pr".into();
        app.dirty = false;
        let mut provider = lsp::Provider::new(
            "fixture".into(),
            1,
            Start {
                generation: 1,
                session: 1,
                language: "python".into(),
                context: Context::default(),
                command: None,
                args: vec![],
            },
        );
        provider.update(&path, 2, vec![(path.clone(), "pr".into(), false)]);
        app.addons.language = Some(provider);
        let ctx = egui::Context::default();
        theme::apply(&ctx, crate::ui_theme::Appearance::Light);
        (root, app, ctx)
    }
    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }
    fn frame(app: &mut EditorApp, ctx: &egui::Context, events: Vec<egui::Event>) {
        crate::test_frame(
            ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(700.0, 400.0),
                )),
                events,
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| app.text_view(ui, ctx));
            },
        );
    }
    #[test]
    fn formatting_has_one_undo_step_and_rejects_stale_edits() {
        let (_root, mut app, ctx) = fixture();
        let path = app.active_file.clone().unwrap();
        frame(&mut app, &ctx, vec![]);
        app.addons
            .language
            .as_mut()
            .unwrap()
            .changes
            .push_back(lsp::Edit {
                path: path.clone(),
                before: Arc::from("pr"),
                after: "print()".into(),
                cursor: 7,
            });
        app.apply_language_changes(&ctx);
        assert_eq!(app.buffer, "print()");
        assert!(app.dirty);
        assert_eq!(fs::read_to_string(&path).unwrap(), "pr");
        assert!(app.restore_source_edit(&ctx, false));
        assert_eq!(app.buffer, "pr");
        assert!(app.restore_source_edit(&ctx, true));
        app.addons
            .language
            .as_mut()
            .unwrap()
            .changes
            .push_back(lsp::Edit {
                path,
                before: Arc::from("pr"),
                after: "obsolete".into(),
                cursor: 0,
            });
        app.apply_language_changes(&ctx);
        assert_eq!(app.buffer, "print()");
    }
    #[test]
    fn completion_keyboard_selection_acceptance_and_escape_preserve_text_input() {
        let (_root, mut app, ctx) = fixture();
        frame(&mut app, &ctx, vec![]);
        ctx.memory_mut(|m| m.request_focus(app.editor_id()));
        let mut state = egui::TextEdit::load_state(&ctx, app.editor_id()).unwrap();
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(2))));
        state.store(&ctx, app.editor_id());
        let provider = app.addons.language.as_mut().unwrap();
        for label in ["print", "property"] {
            provider.completions.push(lsp::Completion { label:label.into(),cursor:label.len(),edits:json!([{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":2}},"newText":label}]) });
        }
        frame(&mut app, &ctx, vec![key(egui::Key::ArrowDown)]);
        assert_eq!(app.addons.language.as_ref().unwrap().selected, 1);
        assert_eq!(app.buffer, "pr");
        frame(&mut app, &ctx, vec![key(egui::Key::Enter)]);
        assert_eq!(app.buffer, "property");
        assert!(!app.buffer.contains('\n'));
        assert!(app.addons.language.as_ref().unwrap().completions.is_empty());
        frame(&mut app, &ctx, vec![egui::Event::Text("x".into())]);
        assert_eq!(app.buffer, "propertyx");
        app.addons
            .language
            .as_mut()
            .unwrap()
            .completions
            .push(lsp::Completion {
                label: "ignored".into(),
                edits: json!([]),
                cursor: 0,
            });
        frame(&mut app, &ctx, vec![key(egui::Key::Escape)]);
        assert!(app.addons.language.as_ref().unwrap().completions.is_empty());
        assert_eq!(app.buffer, "propertyx");
    }
    #[test]
    fn problems_fit_narrow_panels_and_click_opens_the_location() {
        let (root, mut app, ctx) = fixture();
        let path = root.path().join("b.py");
        fs::write(&path, "a\nbad\n").unwrap();
        app.addons.language.as_mut().unwrap().diagnostics.insert(
            path.clone(),
            vec![lsp::Diagnostic {
                path: path.clone(),
                range: lsp::protocol::Range {
                    start: lsp::protocol::Position {
                        line: 1,
                        character: 1,
                    },
                    end: lsp::protocol::Position {
                        line: 1,
                        character: 3,
                    },
                },
                severity: 1,
                source: "mypy".into(),
                message: "A long type mismatch message ".repeat(30),
                offsets: None,
            }],
        );
        let mut position = None;
        for width in [320.0, 1000.0] {
            let output = crate::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 300.0),
                    )),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| app.problems_ui(ui));
                    assert!(ctx.globally_used_rect().right() <= width + 1.0);
                },
            );
            position = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text.starts_with("Error ") => {
                    Some(t.visual_bounding_rect().left_center() + egui::vec2(20.0, 0.0))
                }
                _ => None,
            });
        }
        let pos = position.expect("Problems must show an error row");
        for pressed in [true, false] {
            crate::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000.0, 300.0),
                    )),
                    events: vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| app.problems_ui(ui));
                },
            );
        }
        assert_eq!(app.active_file.as_deref(), Some(Path::new(&path)));
        assert_eq!(app.pending_editor_cursor, Some(3));
    }
    #[test]
    fn navigation_opens_an_existing_unsaved_tab_at_the_server_location() {
        let (root, mut app, ctx) = fixture();
        let original = app.active_file.clone().unwrap();
        let target = root.path().join("b.py");
        fs::write(&target, "saved\n").unwrap();
        app.open_file(target.clone());
        app.buffer = "# draft\nclass Greeter:\n    pass\n".into();
        app.mark_modified();
        app.activate_file(original.clone());
        app.buffer = "from b import Greeter\nGreeter()\n".into();
        app.mark_modified();

        app.addons.language.as_mut().unwrap().navigation = Some(lsp::NavigationResult {
            action: NavigationAction::Definition,
            locations: Ok(vec![lsp::Location {
                path: target.clone(),
                position: lsp::protocol::Position {
                    line: 1,
                    character: 6,
                },
            }]),
        });
        app.language_navigation_ui(&ctx);
        assert_eq!(app.open_files.len(), 2);
        assert_eq!(app.active_file.as_ref(), Some(&target));
        assert_eq!(app.pending_editor_cursor, Some(14));
        assert!(app.buffer.contains("class Greeter"));
        assert!(app.unsaved_files[&original].contains("Greeter()"));
        assert_eq!(fs::read_to_string(target).unwrap(), "saved\n");
    }

    #[test]
    fn f12_shortcuts_use_the_editor_focus_and_report_unavailable_actions() {
        let (_root, mut app, ctx) = fixture();
        frame(&mut app, &ctx, vec![]);
        let shortcut = |modifiers| {
            [true, false]
                .map(|pressed| egui::Event::Key {
                    key: egui::Key::F12,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                })
                .to_vec()
        };
        let previous = app.status.clone();
        frame(&mut app, &ctx, shortcut(egui::Modifiers::NONE));
        assert_eq!(app.status, previous);

        ctx.memory_mut(|m| m.request_focus(app.editor_id()));
        for (action, modifiers, _) in NAVIGATION_ACTIONS {
            frame(&mut app, &ctx, shortcut(modifiers));
            assert!(
                app.status.starts_with(action.label()),
                "Shortcut for {} left status at {:?}",
                action.label(),
                app.status
            );
            assert!(app.status.contains("language addon"));
        }
    }

    #[test]
    fn legacy_commands_migrate_without_overwriting_explicit_addon_settings() {
        let (_root, mut app, ctx) = fixture();
        app.settings.lsp.rust.command = "/custom/rust".into();
        app.settings.lsp.python.command = "/legacy/python".into();
        app.settings.lsp.servers.insert(
            "lsp-python".into(),
            lsp::ServerConfig {
                command: "/explicit/python".into(),
                args: vec![],
            },
        );
        app.update_navigation(&ctx);
        assert_eq!(app.settings.lsp.servers["lsp-rust"].command, "/custom/rust");
        assert_eq!(
            app.settings.lsp.servers["lsp-python"].command,
            "/explicit/python"
        );
        assert!(app.addons.language.is_none());
    }
}
