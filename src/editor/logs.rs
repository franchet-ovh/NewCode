//! Bottom-panel log viewer; records remain process-local and independent of workspaces.
use crate::logging::session::{self, Source};
use eframe::egui;
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Terminal,
    Logs,
    Problems,
}
pub(super) struct Logs {
    pub source: Option<Source>,
    query: String,
    level: log::Level,
    follow: bool,
}
impl Default for Logs {
    fn default() -> Self {
        Self {
            source: None,
            query: String::new(),
            level: log::Level::Trace,
            follow: true,
        }
    }
}
impl Logs {
    pub(super) fn show_diagnostics(&mut self) {
        self.source = None;
        self.query.clear();
        self.level = log::Level::Warn;
        self.follow = true;
    }

    fn matches(&self, entry: &session::Entry, query: &str) -> bool {
        self.source.is_none_or(|s| s == entry.source)
            && entry.level <= self.level
            && entry.text.to_lowercase().contains(query)
    }
    pub(super) fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("log_source").selected_text(self.source.map_or("All",Source::label)).show_ui(ui,|ui| {
                ui.selectable_value(&mut self.source,None,"All");
                for source in Source::ALL {ui.selectable_value(&mut self.source,Some(source),source.label());}
            });
            egui::ComboBox::from_id_salt("log_level").selected_text(format!("{} and above",self.level)).show_ui(ui,|ui|{
                for level in [log::Level::Trace,log::Level::Debug,log::Level::Info,log::Level::Warn,log::Level::Error] {ui.selectable_value(&mut self.level,level,level.as_str());}
            }).response.on_hover_text("Filters captured records. Use --log-level debug at launch to capture Debug diagnostics.");
            ui.add(focus_addon_support::ui_theme::singleline(&mut self.query).hint_text("Search logs").desired_width(140.0));
            ui.checkbox(&mut self.follow,"Follow latest");
            if ui.add(focus_addon_support::ui_theme::control_button("Clear")).clicked(){ session::clear(self.source); }
        });
        let query = self.query.to_lowercase();
        let entries: Vec<_> = session::snapshot()
            .into_iter()
            .filter(|entry| self.matches(entry, &query))
            .collect();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(focus_addon_support::ui_theme::control_button(
                    "Copy visible logs",
                ))
                .clicked()
            {
                ui.ctx().copy_text(
                    entries
                        .iter()
                        .map(|e| e.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
            ui.small(format!("{} records · current session", entries.len()));
        });
        if entries.is_empty() {
            ui.label("No logs match the current filters.");
        }
        let row_height = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
        let out = egui::ScrollArea::both()
            .min_scrolled_height(0.0)
            .max_height(ui.available_height().max(0.0))
            .id_salt(("logs", self.source))
            .stick_to_bottom(self.follow)
            .auto_shrink([false, false])
            .show_rows(ui, row_height, entries.len(), |ui, rows| {
                for row in rows {
                    let entry = &entries[row];
                    let color = match entry.level {
                        log::Level::Error => crate::ui_theme::colors(ui).error,
                        log::Level::Warn => crate::ui_theme::colors(ui).warning,
                        _ => ui.visuals().text_color(),
                    };
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!(
                                "[{}] {}",
                                entry.source.label(),
                                entry.text
                            ))
                            .monospace()
                            .color(color),
                        )
                        .selectable(true)
                        .wrap_mode(egui::TextWrapMode::Extend),
                    )
                    .on_hover_text(&entry.timestamp);
                }
            });
        if out.inner_rect.contains(
            ui.input(|i| i.pointer.hover_pos())
                .unwrap_or(egui::Pos2::ZERO),
        ) && ui.input(|i| i.smooth_scroll_delta.y > 0.0)
        {
            self.follow = false;
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod layout_tests;
