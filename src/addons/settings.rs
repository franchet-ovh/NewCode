//! Manifest-declared workspace settings; saving never touches the running process.
use super::{Addon, BTreeMap, egui};
use crate::ui_theme as theme;

pub(crate) struct SettingsUpdate {
    pub addon: String,
    pub values: BTreeMap<String, String>,
}

pub(super) struct Draft {
    addon: String,
    generation: u64,
    values: BTreeMap<String, String>,
    result: Option<Result<(), String>>,
}

pub(super) fn show(
    ui: &mut egui::Ui,
    draft: &mut Option<Draft>,
    addon: &Addon,
    generation: u64,
    enabled: bool,
    container: bool,
) -> Option<SettingsUpdate> {
    if addon.manifest.settings.is_empty() {
        return None;
    }
    let draft = draft.get_or_insert_with(|| Draft::new(addon, generation));
    if draft.addon != addon.manifest.id || draft.generation != generation {
        *draft = Draft::new(addon, generation);
    }
    let mut update = None;
    theme::card(ui, |ui| {
        ui.strong("Workspace settings");
        ui.label(if container {
            "Saved for this workspace. Values are used inside the active Dev Container."
        } else {
            "Saved for this workspace."
        });
        ui.label("Restart the addon after saving to apply changes.");
        ui.add_enabled_ui(enabled, |ui| {
            for setting in &addon.manifest.settings {
                let value = draft.values.entry(setting.key.clone()).or_default();
                let id = (&addon.manifest.id, &setting.key);
                let changed = if setting.options.is_empty() {
                    theme::text_field(
                        ui,
                        id,
                        &setting.label,
                        value,
                        false,
                        &setting.placeholder,
                        &setting.description,
                    )
                    .changed()
                } else {
                    show_choice(ui, id, setting, value)
                };
                if changed {
                    draft.result = None;
                }
            }
            if theme::role_button(ui, "Save settings", theme::ButtonRole::Primary).clicked() {
                draft.result = None;
                update = Some(SettingsUpdate {
                    addon: draft.addon.clone(),
                    values: draft.values.clone(),
                });
            }
        });
        if let Some(result) = &draft.result {
            match result {
                Ok(()) => theme::text(
                    ui,
                    "Settings saved. Restart the addon to apply changes.",
                    focus_addon_sdk::TextRole::Success,
                ),
                Err(error) => theme::text(ui, error, focus_addon_sdk::TextRole::Error),
            }
        }
    });
    ui.add_space(16.0);
    update
}

fn show_choice(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    setting: &focus_addon_sdk::Setting,
    value: &mut String,
) -> bool {
    let default_label = if setting.placeholder.is_empty() {
        "Default"
    } else {
        &setting.placeholder
    };
    let selected = if value.is_empty() {
        default_label
    } else {
        setting
            .options
            .iter()
            .find(|option| option.value == *value)
            .map_or("Invalid selection", |option| option.label.as_str())
    };
    ui.label(&setting.label);
    let response = egui::ComboBox::from_id_salt(id)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            let mut changed = ui
                .selectable_value(value, String::new(), default_label)
                .changed();
            for option in &setting.options {
                changed |= ui
                    .selectable_value(value, option.value.clone(), &option.label)
                    .changed();
            }
            changed
        });
    if !setting.description.is_empty() {
        ui.small(&setting.description);
    }
    response.inner.unwrap_or(false)
}

impl Draft {
    fn new(addon: &Addon, generation: u64) -> Self {
        Self {
            addon: addon.manifest.id.clone(),
            generation,
            values: addon
                .manifest
                .settings
                .iter()
                .map(|setting| {
                    (
                        setting.key.clone(),
                        addon.seed[&setting.key].as_str().unwrap_or_default().into(),
                    )
                })
                .collect(),
            result: None,
        }
    }

    pub(super) fn saved(&mut self, result: Result<(), String>) {
        self.result = Some(result);
    }
}

#[cfg(test)]
mod tests;
