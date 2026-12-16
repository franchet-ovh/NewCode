//! Fixed header/composer and a separately scrolling, compact file list.
use super::{GitUi, presentation::fixed_label};
use crate::ui_theme::{self as theme, Icon};
use eframe::egui::{self, RichText};
use std::{path::Path, time::Duration};

impl GitUi {
    pub(super) fn panel_header(&self, ui: &mut egui::Ui) -> bool {
        let mut refresh = false;
        ui.horizontal(|ui| {
            let spinner_size = 20.0;
            let width = (ui.available_width()
                - spinner_size
                - ui.spacing().interact_size.y
                - 2.0 * ui.spacing().item_spacing.x)
                .max(1.0);
            fixed_label(
                ui,
                [width, 28.0],
                egui::Label::new(
                    RichText::new("Source Control")
                        .strong()
                        .color(theme::colors(ui).success),
                )
                .halign(egui::Align::Min)
                .truncate(),
            );
            let spinner_slot = egui::vec2(spinner_size, 28.0);
            ui.allocate_ui(spinner_slot, |ui| {
                ui.set_min_size(spinner_slot);
                if self
                    .refresh
                    .as_ref()
                    .is_some_and(|request| request.foreground)
                    || self.review_request.is_some()
                {
                    ui.ctx().request_repaint_after(Duration::from_millis(200));
                }
                if self.busy()
                    || self.review_request.as_ref().is_some_and(|request| {
                        request.started.elapsed() >= Duration::from_millis(200)
                    })
                    || self.refresh.as_ref().is_some_and(|request| {
                        request.foreground
                            && request.started.elapsed() >= Duration::from_millis(200)
                    })
                {
                    ui.add(egui::Spinner::new().size(spinner_size));
                }
            });
            refresh = ui
                .add_enabled_ui(self.workspace.is_some(), |ui| {
                    theme::action_button(
                        ui,
                        Icon::Refresh,
                        "",
                        focus_addon_sdk::ButtonRole::Secondary,
                    )
                })
                .inner
                .on_hover_text("Refresh repository status")
                .clicked();
        });
        let root = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.root.as_path())
            .or(self.workspace.as_deref());
        let repository = root
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        let branch = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.branch.as_str())
            .unwrap_or("Loading repository…");
        let caption = if self.workspace.is_some() {
            format!("{repository} · {branch}")
        } else {
            "No workspace selected".into()
        };
        fixed_label(
            ui,
            [ui.available_width(), 20.0],
            egui::Label::new(
                RichText::new(caption)
                    .size(12.0)
                    .color(theme::colors(ui).muted),
            )
            .halign(egui::Align::Min)
            .truncate(),
        )
        .on_hover_text(
            root.map(|root| format!("{}\n{branch}", root.display()))
                .unwrap_or_default(),
        );
        ui.separator();
        refresh
    }
    pub(super) fn commit_form(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("Commit message").small().strong());
        let amending = self.amend.is_some();
        let editable = !amending || self.pending.is_none();
        let editor_id = if amending {
            "git_amend_message"
        } else {
            "git_commit_message"
        };
        let message = self
            .amend
            .as_mut()
            .map_or(&mut self.commit, |draft| &mut draft.message);
        egui::ScrollArea::vertical()
            .id_salt(("git_commit_draft", &self.workspace, amending))
            .max_height(52.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_enabled(
                    editable,
                    focus_addon_support::ui_theme::multiline(message)
                        .id(egui::Id::new((editor_id, &self.workspace)))
                        .hint_text("Commit message")
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                );
            });
        let blocker = self.commit_blocker();
        let amend_help = "Amending rewrites the latest commit";
        ui.horizontal_wrapped(|ui| {
            let (label, help) = if amending {
                ("Amend Commit", amend_help)
            } else {
                ("Commit staged", "Commit only the staged changes")
            };
            if ui
                .add_enabled(
                    blocker.is_none(),
                    focus_addon_support::ui_theme::control_button(
                        RichText::new(label).color(theme::colors(ui).on_accent),
                    )
                    .fill(theme::colors(ui).success)
                    .stroke(egui::Stroke::NONE)
                    .min_size(egui::vec2(0.0, 28.0)),
                )
                .on_hover_text(help)
                .on_disabled_hover_text(blocker.unwrap_or_default())
                .clicked()
            {
                self.submit_commit(ui.ctx());
            }
            if amending {
                if ui
                    .add_enabled(
                        self.pending.is_none(),
                        focus_addon_support::ui_theme::control_button("Cancel"),
                    )
                    .on_hover_text("Discard the amend draft")
                    .clicked()
                {
                    self.amend = None;
                }
            } else {
                let blocker = self.amend_blocker();
                if ui
                    .add_enabled(
                        blocker.is_none(),
                        focus_addon_support::ui_theme::control_button("Amend Commit")
                            .min_size(egui::vec2(0.0, 28.0)),
                    )
                    .on_hover_text(amend_help)
                    .on_disabled_hover_text(blocker.unwrap_or_default())
                    .clicked()
                {
                    self.open_amend(ui.ctx());
                }
            }
        });
        let hint = blocker.map(str::to_owned).unwrap_or_else(|| {
            format!(
                "{} staged files",
                self.snapshot
                    .as_ref()
                    .map_or(0, |snapshot| snapshot.staged_count())
            )
        });
        fixed_label(
            ui,
            [ui.available_width(), 18.0],
            egui::Label::new(
                RichText::new(if amending && blocker.is_none() {
                    amend_help
                } else {
                    &hint
                })
                .size(12.0)
                .color(theme::colors(ui).muted),
            )
            .halign(egui::Align::Min)
            .truncate(),
        )
        .on_hover_text(if amending {
            amend_help
        } else {
            "Git uses saved files. Save editor changes before staging."
        });
    }
    pub(super) fn notice_area(&self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        ui.allocate_ui(egui::vec2(width, 24.0), |ui| {
            ui.set_min_size(egui::vec2(width, 24.0));
            if let Some(notice) = &self.notice {
                ui.horizontal(|ui| {
                    let label_width = (width
                        - if notice.details.is_some() {
                            ui.spacing().interact_size.y + ui.spacing().item_spacing.x
                        } else {
                            0.0
                        })
                    .max(1.0);
                    fixed_label(
                        ui,
                        [label_width, 20.0],
                        egui::Label::new(RichText::new(&notice.title).size(12.0).color(
                            if notice.error {
                                theme::colors(ui).error
                            } else {
                                theme::colors(ui).success
                            },
                        ))
                        .halign(egui::Align::Min)
                        .truncate(),
                    )
                    .on_hover_text(&notice.title);
                    if let Some(details) = &notice.details {
                        ui.menu_button("…", |ui| {
                            ui.set_width(280.0);
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    ui.add(egui::Label::new(details).wrap().selectable(true));
                                });
                        })
                        .response
                        .on_hover_text("Show Git details");
                    }
                });
            }
        });
    }
}
