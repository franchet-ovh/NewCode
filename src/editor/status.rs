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
        if let Some(path) = self.active_file.clone() {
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
                                            theme::menu_item(&format!(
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
mod tests {
    use super::*;
    use egui::text::{CCursor, CCursorRange};

    #[test]
    fn cursor_is_one_based_and_uses_characters_not_bytes() {
        for (text, offset, expected) in [
            ("", 0, (1, 1)),
            ("é🦀\n\t文", 2, (1, 3)),
            ("é🦀\n\t文", 3, (2, 1)),
            ("é🦀\n\t文", 5, (2, 3)),
            ("a\r\nb", 3, (2, 1)),
            ("a\n", 99, (2, 1)),
        ] {
            assert_eq!(cursor_position(text, offset), expected);
        }
    }

    #[test]
    fn detects_observed_indentation_and_unknown_or_mixed_buffers() {
        for (text, expected) in [
            ("", "Indentation: unknown"),
            ("plain\n \n\t\n", "Indentation: unknown"),
            ("    a\n        b\n", "Spaces: 4"),
            ("  a\n    b\n      c", "Spaces: 2"),
            ("   a\n      b", "Spaces: 3"),
            ("\ta\n\t\tb", "Tabs"),
            ("\ta\n  b", "Mixed indentation"),
            (" \ta", "Mixed indentation"),
        ] {
            assert_eq!(indentation(text), expected);
        }
    }

    fn labels(app: &EditorApp, ctx: &egui::Context) -> Vec<String> {
        app.status_items(ctx)
            .into_iter()
            .map(|item| item.text)
            .collect()
    }

    #[test]
    fn metadata_tracks_selection_navigation_cached_edits_and_document_lifecycle() {
        let ctx = egui::Context::default();
        let mut app = super::super::tests::test_app();
        let root = tempfile::tempdir().unwrap();
        let rust = root.path().join("a.rs");
        let ts = root.path().join("b.ts");
        std::fs::write(&rust, "é\n    value").unwrap();
        std::fs::write(&ts, "\tvalue").unwrap();
        std::fs::write(
            root.path().join(".editorconfig"),
            "root = true\n[*.ts]\nindent_style = tab\nindent_size = 8\ntab_width = 8\n",
        )
        .unwrap();
        app.dirty = false;
        app.open_files.clear();
        app.active_file = None;
        app.open_file(rust.clone());
        let mut state = egui::TextEdit::load_state(&ctx, app.editor_id()).unwrap_or_default();
        let mut selection = CCursorRange::one(CCursor::new(0));
        selection.primary = CCursor::new(4);
        state.cursor.set_char_range(Some(selection));
        egui::TextEdit::store_state(&ctx, app.editor_id(), state);
        assert!(labels(&app, &ctx).contains(&"Ln 2, Col 3".into()));
        assert!(labels(&app, &ctx).contains(&"Rust".into()));
        app.pending_editor_cursor = Some(1);
        assert!(labels(&app, &ctx).contains(&"Ln 1, Col 2".into()));
        let _ = crate::test_frame(&ctx, Default::default(), |root| {
            egui::CentralPanel::default().show(root, |ui| app.text_view(ui, &ctx));
        });
        assert!(labels(&app, &ctx).contains(&"Spaces: 4 · Tab: 4".into()));
        app.buffer = "\tunsaved".into();
        app.mark_modified();
        assert!(labels(&app, &ctx).contains(&"Spaces: 4 · Tab: 4".into()));
        app.open_file(ts.clone());
        app.refresh_indentation();
        assert!(labels(&app, &ctx).contains(&"TypeScript".into()));
        assert!(labels(&app, &ctx).contains(&"Tabs: 8 · Tab: 8".into()));
        app.activate_file(rust.clone());
        app.refresh_indentation();
        assert_eq!(app.buffer, "\tunsaved");
        assert!(labels(&app, &ctx).contains(&"Spaces: 4 · Tab: 4".into()));
        app.finish_close_file(ts);
        app.finish_close_file(rust);
        let labels = labels(&app, &ctx);
        assert!(
            !labels
                .iter()
                .any(|text| text.starts_with("Ln ") || text == "UTF-8" || text == "Rust")
        );
    }

    #[test]
    fn problems_counts_include_all_files_and_ignore_the_pane_filter() {
        use crate::lsp;
        use focus_addon_sdk::language::Start;

        let ctx = egui::Context::default();
        let mut app = super::super::tests::test_app();
        let empty = "Problems: 0 errors, 0 warnings";
        assert!(labels(&app, &ctx).iter().any(|label| label == empty));
        let mut provider = lsp::Provider::new(
            "fixture".into(),
            1,
            Start {
                generation: 1,
                session: 1,
                language: "python".into(),
                context: Default::default(),
                command: None,
                args: vec![],
            },
        );
        for (path, severities) in [("a.py", [1, 2, 3]), ("b.py", [1, 4, 0])] {
            let path = std::path::PathBuf::from(path);
            provider.diagnostics.insert(
                path.clone(),
                severities
                    .iter()
                    .map(|&severity| lsp::Diagnostic {
                        path: path.clone(),
                        range: lsp::protocol::Range {
                            start: lsp::protocol::Position {
                                line: 0,
                                character: 0,
                            },
                            end: lsp::protocol::Position {
                                line: 0,
                                character: 1,
                            },
                        },
                        severity,
                        source: "fixture".into(),
                        message: "Reported problem".into(),
                        offsets: None,
                    })
                    .collect(),
            );
        }
        app.addons.language = Some(provider);
        app.navigation.problems_query = "no matching diagnostics".into();
        assert!(
            labels(&app, &ctx)
                .iter()
                .any(|label| label == "Problems: 2 errors, 1 warnings")
        );
        app.addons.language.as_mut().unwrap().diagnostics.clear();
        assert!(labels(&app, &ctx).iter().any(|label| label == empty));
    }

    fn text_rect(output: &egui::FullOutput, label: &str) -> Option<egui::Rect> {
        fn visit(shape: &egui::Shape, label: &str) -> Option<egui::Rect> {
            match shape {
                egui::Shape::Text(text) if text.galley.job.text.starts_with(label) => {
                    Some(text.visual_bounding_rect())
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| visit(shape, label)),
                _ => None,
            }
        }
        output
            .shapes
            .iter()
            .rev()
            .find_map(|shape| visit(&shape.shape, label))
    }

    #[test]
    fn status_fits_viewports_and_opens_problems_logs_and_git() {
        for width in [320.0, 600.0, 900.0, 1440.0] {
            let ctx = egui::Context::default();
            theme::apply(&ctx, crate::ui_theme::Appearance::Light);
            let mut app = super::super::tests::test_app();
            app.status = "Saved /very/long/path/".repeat(30);
            app.active_file = Some("test.py".into());
            let mut frame = |events| {
                crate::test_frame(
                    &ctx,
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 600.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |root| {
                        app.status_bar(root);
                        assert!(
                            ctx.globally_used_rect().right() <= width + 1.0,
                            "status overflows at {width}: {:?}",
                            ctx.globally_used_rect()
                        );
                    },
                )
            };
            let click = |pos| {
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            };
            let output = frame(vec![]);
            assert!(text_rect(&output, "Ln 1, Col 1").is_some());
            let center = |output: &egui::FullOutput, label: &str| {
                text_rect(output, label)
                    .unwrap_or_else(|| panic!("missing status text at {width}: {label}"))
                    .center()
            };
            let visible = text_rect(&output, "Problems:").is_some();
            if width == 320.0 {
                assert!(!visible);
            } else if width == 1440.0 {
                assert!(visible);
            }
            frame(click(center(&output, "More")));
            let output = frame(vec![]);
            frame(click(center(&output, "No workspace")));
            let mut output = frame(vec![]);
            if !visible {
                frame(click(center(&output, "More")));
                output = frame(vec![]);
            }
            frame(click(center(&output, "Problems:")));
            assert!(
                app.bottom_tab == Tab::Problems,
                "Problems navigation failed at width {width}"
            );
            assert!(
                app.sidebar_mode == SidebarMode::Git,
                "Git navigation failed at width {width}"
            );
            if width < mobile::BREAKPOINT {
                assert!(app.mobile.panel == Some(mobile::MobilePanel::Problems));
            }
        }
        // Navigation restores a useful log filter even after the viewer was filtered elsewhere.
        let ctx = egui::Context::default();
        let mut app = super::super::tests::test_app();
        app.logs.source = Some(session::Source::Git);
        app.status_action(Action::Logs, &ctx, true);
        assert!(app.logs.source.is_none());
        assert!(app.bottom_tab == Tab::Logs);
        assert!(app.mobile.panel == Some(mobile::MobilePanel::Logs));
    }
}
