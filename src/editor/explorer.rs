//! Workspace tree rendering, entry context menus, path changes, and rename UI.

use super::EditorApp;
use super::deletion::Deletion;
use crate::lsp::{self, SymbolStatus, protocol::SymbolTarget};
use crate::ui_theme::{self as theme, Icon};
use eframe::egui;
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub(super) struct TreeEntry {
    path: PathBuf,
    name: OsString,
    is_dir: bool,
}

#[cfg(test)]
impl TreeEntry {
    fn snapshot(path: PathBuf) -> Self {
        Self {
            name: path.file_name().unwrap_or_default().to_os_string(),
            is_dir: path.is_dir(),
            path,
        }
    }
}

fn sort_entries(entries: &mut [TreeEntry]) {
    // Filesystem metadata can change mid-sort; compare only captured values.
    entries.sort_by(|a, b| (!a.is_dir, &a.name).cmp(&(!b.is_dir, &b.name)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorting_uses_snapshot_after_filesystem_changes() {
        let root = tempfile::tempdir().unwrap();
        let mut entries = Vec::new();
        for (name, is_dir) in [
            ("z-folder", true),
            ("z-file", false),
            ("a-folder", true),
            ("a-file", false),
        ] {
            let path = root.path().join(name);
            if is_dir {
                fs::create_dir(&path).unwrap();
            } else {
                fs::write(&path, "").unwrap();
            }
            entries.push(TreeEntry::snapshot(path));
        }
        // Replace one directory with a file and remove the other entirely.
        fs::remove_dir(root.path().join("z-folder")).unwrap();
        fs::write(root.path().join("z-folder"), "").unwrap();
        fs::remove_dir(root.path().join("a-folder")).unwrap();
        sort_entries(&mut entries);
        let names: Vec<_> = entries
            .iter()
            .map(|entry| entry.name.to_str().unwrap())
            .collect();
        assert_eq!(names, ["a-folder", "z-folder", "a-file", "z-file"]);
        assert!(entries[0].is_dir && entries[1].is_dir);
        assert!(!entries[2].is_dir && !entries[3].is_dir);
    }
}

impl EditorApp {
    pub(super) fn tree(&mut self, ui: &mut egui::Ui, dir: &Path) {
        self.tree_at_depth(ui, dir, 0);
    }

    fn tree_at_depth(&mut self, ui: &mut egui::Ui, dir: &Path, depth: usize) {
        let metrics = theme::metrics(ui);
        if self
            .creation
            .as_ref()
            .is_some_and(|entry| entry.parent == dir)
        {
            ui.horizontal(|ui| {
                ui.add_space(8.0 + depth as f32 * metrics.tree_indent);
                ui.vertical(|ui| self.creation_row(ui));
            });
        }
        let entries = self
            .explorer_cache
            .entry(dir.to_path_buf())
            .or_insert_with(|| {
                let mut entries: Vec<_> = fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| {
                        let is_dir = entry
                            .file_type()
                            .map(|kind| {
                                if kind.is_symlink() {
                                    entry.path().is_dir()
                                } else {
                                    kind.is_dir()
                                }
                            })
                            .unwrap_or(false);
                        TreeEntry {
                            path: entry.path(),
                            name: entry.file_name(),
                            is_dir,
                        }
                    })
                    .collect();
                sort_entries(&mut entries);
                entries
            })
            .clone();
        for entry in entries {
            let path = entry.path;
            let name = entry.name.to_string_lossy();
            if entry.is_dir {
                let id = ui.make_persistent_id(("folder", &path));
                let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
                    ui.ctx(),
                    id,
                    false,
                );
                if self
                    .creation
                    .as_ref()
                    .is_some_and(|entry| entry.needs_focus && entry.parent.starts_with(&path))
                {
                    state.set_open(true);
                }
                let response = self.explorer_row(ui, &path, &name, depth, Some(state.is_open()));
                if response.clicked() {
                    state.set_open(!state.is_open());
                }
                let open = state.is_open();
                state.store(ui.ctx());
                response.context_menu(|ui| self.file_menu(ui, &path));
                if open {
                    self.tree_at_depth(ui, &path, depth + 1);
                } else {
                    self.explorer_cache
                        .retain(|cached, _| !cached.starts_with(&path));
                }
            } else {
                let response = self.explorer_row(ui, &path, &name, depth, None);
                if response.double_clicked() {
                    self.open_file(path.clone());
                } else if response.clicked() {
                    self.preview_file(path.clone());
                }
                response.context_menu(|ui| self.file_menu(ui, &path));
            }
        }
    }

    fn explorer_row(
        &self,
        ui: &mut egui::Ui,
        path: &Path,
        name: &str,
        depth: usize,
        expanded: Option<bool>,
    ) -> egui::Response {
        let metrics = theme::metrics(ui);
        let colors = theme::colors(ui);
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), metrics.tree_row_height),
            egui::Sense::hover(),
        );
        let id = egui::Id::new((
            if expanded.is_some() {
                "explorer_folder_name"
            } else {
                "explorer_file_row"
            },
            path,
        ));
        let response = ui.interact(rect, id, egui::Sense::click());
        let selected = expanded.is_none() && self.active_file.as_deref() == Some(path);
        let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
        if selected || response.hovered() {
            painter.rect_filled(
                rect,
                0.0,
                if selected {
                    colors.selection
                } else {
                    colors.hover
                },
            );
        }
        if response.has_focus() {
            painter.rect_stroke(
                rect.shrink(1.0),
                0.0,
                egui::Stroke::new(1.0, colors.accent),
                egui::StrokeKind::Inside,
            );
        }
        let decoration = if expanded.is_none() {
            self.git_ui.explorer_decoration(path)
        } else {
            None
        };
        let right_padding = if let Some(decoration) = decoration {
            painter.text(
                rect.right_center() - egui::vec2(12.0, 0.0),
                egui::Align2::CENTER_CENTER,
                decoration.letter,
                egui::FontId::monospace(11.0),
                decoration.color(colors),
            );
            26.0
        } else {
            8.0
        };
        let file_type = (expanded.is_none() && self.panels).then(|| {
            crate::syntax::language(path.extension().and_then(|ext| ext.to_str()).unwrap_or("")).0
        });
        let mut text_right = (rect.right() - right_padding).max(rect.left());
        if let Some(file_type) = file_type.filter(|_| rect.width() >= 230.0) {
            let galley = painter.layout_no_wrap(
                file_type.to_owned(),
                egui::FontId::proportional(11.0),
                colors.muted,
            );
            text_right -= galley.size().x + 8.0;
            painter.galley(
                egui::pos2(text_right + 4.0, rect.center().y - galley.size().y / 2.0),
                galley,
                colors.muted,
            );
        }
        let painter = painter.with_clip_rect(egui::Rect::from_min_max(
            rect.min,
            egui::pos2(text_right, rect.bottom()),
        ));
        let icon_x = rect.left() + 19.0 + depth as f32 * metrics.tree_indent;
        if let Some(open) = expanded {
            let center = egui::pos2(icon_x + 6.0, rect.center().y);
            let points = if open {
                vec![
                    center + egui::vec2(-3.5, -2.0),
                    center + egui::vec2(3.5, -2.0),
                    center + egui::vec2(0.0, 3.0),
                ]
            } else {
                vec![
                    center + egui::vec2(-2.0, -3.5),
                    center + egui::vec2(-2.0, 3.5),
                    center + egui::vec2(3.0, 0.0),
                ]
            };
            painter.add(egui::Shape::convex_polygon(
                points,
                colors.muted,
                egui::Stroke::NONE,
            ));
        } else {
            let (kind, color) = theme::file_kind(ui, path);
            painter.text(
                egui::pos2(icon_x + 6.0, rect.center().y),
                egui::Align2::CENTER_CENTER,
                kind,
                egui::FontId::monospace(10.0),
                color,
            );
        }
        let text_x = icon_x + 20.0;
        let mut job = egui::text::LayoutJob::single_section(
            name.into(),
            egui::TextFormat::simple(
                egui::TextStyle::Body.resolve(ui.style()),
                if selected {
                    colors.accent_strong
                } else {
                    colors.text
                },
            ),
        );
        job.wrap.max_width = (text_right - text_x).max(0.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        painter.galley(
            egui::pos2(text_x, rect.center().y - galley.size().y * 0.5),
            galley,
            colors.text,
        );
        let status = decoration
            .map(|decoration| format!("{}{}", decoration.description, decoration.scope()));
        response.widget_info(|| {
            let label = match &status {
                Some(status) => format!("{name}, {status}"),
                None => name.to_owned(),
            };
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
        });
        let tooltip = if let Some(status) = status {
            format!("{}\n{status}", path.display())
        } else {
            path.display().to_string()
        };
        response.on_hover_text(if let Some(file_type) = file_type {
            format!("{tooltip}\n{file_type}")
        } else {
            tooltip
        })
    }

    pub(super) fn file_menu(&mut self, ui: &mut egui::Ui, path: &Path) {
        if ui.add(crate::ui_theme::menu_item("Rename…")).clicked() {
            self.rename_target = Some(path.to_path_buf());
            self.rename_text = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            ui.close();
        }
        if ui.add(crate::ui_theme::menu_item("Move to…")).clicked() {
            crate::file_picker::request(
                ui.ctx(),
                crate::file_picker::Purpose::Move(path.to_path_buf()),
                path.parent(),
            );
            ui.close();
        }
        ui.separator();
        let delete = ui.add(crate::ui_theme::menu_item(
            egui::RichText::new("Delete…").color(theme::colors(ui).error),
        ));
        ui.interact(
            delete.rect,
            egui::Id::new(("explorer_delete_action", path)),
            egui::Sense::hover(),
        );
        if delete.clicked() {
            self.deletion = Some(Deletion {
                path: path.to_path_buf(),
                error: String::new(),
                needs_focus: true,
            });
            ui.close();
        }
    }

    pub(super) fn explorer_panel(&mut self, ui: &mut egui::Ui) {
        let workspace = self.settings.workspace.as_ref().cloned();
        let outside = self
            .creation
            .as_ref()
            .filter(|entry| {
                workspace
                    .as_ref()
                    .is_none_or(|root| !entry.parent.starts_with(root))
            })
            .map(|entry| entry.parent.clone());
        if let Some(parent) = outside {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("Create in {}", parent.display()))
                        .small()
                        .color(theme::colors(ui).accent),
                )
                .wrap(),
            );
            self.creation_row(ui);
            ui.separator();
        }
        let outline_id = egui::Id::new("explorer_outline_expanded");
        let expanded = ui
            .ctx()
            .data(|data| data.get_temp(outline_id).unwrap_or(true));
        let header_height = ui.spacing().interact_size.y;
        let project_height = workspace
            .as_ref()
            .map_or(0.0, |_| theme::metrics(ui).project_row_height);
        let available = (ui.available_height() - project_height - header_height).max(0.0);
        let outline_space = if expanded {
            (available * 0.35).min(260.0)
        } else {
            0.0
        };
        let tree_scroll = egui::ScrollArea::vertical()
            .id_salt("explorer_tree")
            .max_height(available - outline_space)
            .auto_shrink([false, true]);
        if let Some(root) = workspace.as_deref() {
            let colors = theme::colors(ui);
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), project_height),
                egui::Sense::hover(),
            );
            ui.painter().hline(
                rect.x_range(),
                rect.top(),
                egui::Stroke::new(1.0, colors.border),
            );
            ui.painter().hline(
                rect.x_range(),
                rect.bottom(),
                egui::Stroke::new(1.0, colors.border),
            );
            let label = root
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_uppercase();
            let chevron = rect.left_center() + egui::vec2(12.0, 0.0);
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    chevron + egui::vec2(-3.5, -2.0),
                    chevron + egui::vec2(3.5, -2.0),
                    chevron + egui::vec2(0.0, 3.0),
                ],
                colors.muted,
                egui::Stroke::NONE,
            ));
            let mut job = egui::text::LayoutJob::simple_singleline(
                label,
                egui::FontId::proportional(11.0),
                colors.text,
            );
            job.wrap.max_width = (rect.width() - 30.0).max(0.0);
            job.wrap.max_rows = 1;
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
            ui.painter().galley(
                egui::pos2(rect.left() + 22.0, rect.center().y - galley.size().y * 0.5),
                galley,
                colors.text,
            );
        }
        tree_scroll.show(ui, |ui| {
            if let Some(root) = workspace.as_deref() {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add_space(5.0);
                self.tree(ui, root);
            } else {
                ui.vertical_centered(|ui| {
                    theme::empty_art(ui, Icon::Folder, theme::colors(ui).accent);
                    ui.strong("Your project starts here");
                    ui.label("Choose a workspace to browse its files.");
                    if theme::action_button(
                        ui,
                        Icon::Folder,
                        "Open workspace",
                        focus_addon_sdk::ButtonRole::Primary,
                    )
                    .clicked()
                    {
                        self.choose_workspace(ui.ctx());
                    }
                });
            }
        });
        let header = focus_addon_support::ui_theme::control_button(
            egui::RichText::new(if expanded {
                "▾  Outline"
            } else {
                "▸  Outline"
            })
            .strong(),
        )
        .truncate()
        .min_size(egui::vec2(0.0, header_height))
        .frame_when_inactive(false);
        let response = ui.add(header);
        let border = theme::colors(ui).border;
        ui.painter().hline(
            response.rect.left()..=ui.max_rect().right(),
            response.rect.top(),
            egui::Stroke::new(1.0, border),
        );
        if response.clicked() {
            ui.ctx()
                .data_mut(|data| data.insert_temp(outline_id, !expanded));
            ui.ctx().request_repaint();
        }
        if expanded && !response.clicked() {
            self.explorer_outline(ui);
        }
    }

    pub(super) fn explorer_outline(&mut self, ui: &mut egui::Ui) {
        let active = self.active_file.as_deref();
        let output = active.and_then(|path| self.addons.document_outline(path, &self.buffer));
        let scroll = egui::ScrollArea::vertical()
            .auto_shrink([false, true])
            .max_height(ui.available_height().max(0.0));
        let (Some(active), Some(output)) = (active, output.filter(|o| !o.symbols.is_empty()))
        else {
            let message = match output.map(|o| o.symbol_status) {
                _ if active.is_none() => "Open a file to see its symbols.",
                Some(SymbolStatus::Ready) => "No symbols found.",
                Some(SymbolStatus::Loading) => "Loading symbols…",
                Some(SymbolStatus::Unsupported) => {
                    "The language server does not provide document symbols."
                }
                Some(SymbolStatus::Failed) => "Could not load document symbols.",
                _ => "No language server is running for this file.",
            };
            scroll.id_salt("explorer_outline_status").show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| ui.colored_label(theme::colors(ui).muted, message));
            });
            return;
        };
        let row_height = ui.spacing().interact_size.y;
        let tree_indent = theme::metrics(ui).tree_indent;
        let symbols = &output.symbols;
        let mut target = None;
        scroll
            .id_salt(("explorer_outline_symbols", active))
            .show_rows(ui, row_height, symbols.len(), |ui, rows| {
                for index in rows {
                    let symbol = &symbols[index];
                    let mut depth = 0;
                    let mut parent = symbol.parent;
                    while let Some(index) = parent {
                        depth += 1;
                        parent = symbols[index].parent;
                    }
                    let kind = super::navigation::kind(symbol.kind);
                    let name = match &symbol.container {
                        Some(container) => format!("{} · {container}", symbol.name),
                        None => symbol.name.clone(),
                    };
                    ui.horizontal(|ui| {
                        let indent = (depth as f32 * tree_indent).min(ui.available_width() * 0.4);
                        ui.add_space(8.0 + indent);
                        if ui
                            .add(
                                focus_addon_support::ui_theme::control_button(&name)
                                    .right_text(egui::RichText::new(kind).weak())
                                    .truncate()
                                    .frame_when_inactive(false),
                            )
                            .on_hover_text(format!("{name} · {kind} · line {}", symbol.line))
                            .clicked()
                        {
                            target = Some(symbol.target.clone());
                        }
                    });
                }
            });
        if let Some(target) = target {
            match target {
                SymbolTarget::Document(offset) => {
                    if self.activate_file(active.to_path_buf()) {
                        self.reveal_symbol(ui.ctx(), offset);
                    }
                }
                SymbolTarget::File { uri, position } => {
                    if let Some(path) = self
                        .addons
                        .language
                        .as_ref()
                        .and_then(|provider| provider.path(&uri))
                        && self.open_file(path)
                        && let Some(offset) = lsp::protocol::offset(&self.buffer, position)
                    {
                        self.reveal_symbol(ui.ctx(), offset);
                    }
                }
            }
        }
    }

    pub(super) fn rename_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = self.rename_target.clone() {
            egui::Window::new("Rename")
                .collapsible(false)
                .default_width((ctx.viewport_rect().width() - 40.0).min(300.0))
                .show(ctx, |ui| {
                    ui.add(
                        focus_addon_support::ui_theme::singleline(&mut self.rename_text)
                            .desired_width(ui.available_width()),
                    );
                    ui.horizontal(|ui| {
                        if ui
                            .add(focus_addon_support::ui_theme::control_button("Rename"))
                            .clicked()
                        {
                            let dest = path.with_file_name(&self.rename_text);
                            self.status = match fs::rename(&path, &dest) {
                                Ok(()) => {
                                    self.update_open_path(&path, &dest);
                                    "Renamed".into()
                                }
                                Err(e) => format!("Rename failed: {e}"),
                            };
                            self.rename_target = None;
                        }
                        if ui
                            .add(focus_addon_support::ui_theme::control_button("Cancel"))
                            .clicked()
                        {
                            self.rename_target = None;
                        }
                    });
                });
        }
    }
}
