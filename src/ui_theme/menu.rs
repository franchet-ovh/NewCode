//! Flat, full-width actions for editor menus. Keep toolbar/dialog controls separate.
use eframe::egui::{self, AtomExt as _};
use egui::containers::menu::{SubMenu, SubMenuButton};

#[derive(Clone, Default)]
struct Navigation {
    pass: Option<u64>,
    rows: Vec<egui::Id>,
    focus_first: bool,
}

// egui's spatial navigation includes widgets behind popups. Cycle only through
// this menu's enabled rows; leave search fields and nested menus their own focus.
fn begin_navigation(ui: &egui::Ui) -> egui::Id {
    let ctx = ui.ctx();
    let id = egui::containers::menu::find_menu_root(ui)
        .id
        .with("menu_row_navigation");
    let pass = ctx.cumulative_pass_nr();
    let state = ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_default::<Navigation>(id);
        (state.pass != Some(pass)).then(|| std::mem::take(state))
    });
    if let Some(mut state) = state {
        let fresh = state.pass.is_none_or(|old| old + 1 < pass);
        let focused = ctx.memory(|memory| memory.focused());
        let focused_inside = focused
            .and_then(|id| ctx.read_response(id))
            .is_some_and(|response| response.layer_id == ui.layer_id());
        // Popup sizing passes disable their contents; retain the initial focus
        // request until the first interactive pass.
        state.focus_first = (state.focus_first || fresh) && !focused_inside;
        let focused_row = ctx.memory(|memory| {
            state
                .rows
                .iter()
                .position(|row| memory.had_focus_last_frame(*row))
        });
        if !fresh && let Some(index) = focused_row {
            let direction = ui.input_mut(|input| {
                if input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab)
                    || input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)
                {
                    -1
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)
                    || input.consume_key(egui::Modifiers::NONE, egui::Key::Tab)
                {
                    1
                } else {
                    0
                }
            });
            if direction != 0 {
                let next =
                    (index as isize + direction).rem_euclid(state.rows.len() as isize) as usize;
                ctx.memory_mut(|memory| {
                    memory.move_focus(egui::FocusDirection::None);
                    memory.request_focus(state.rows[next]);
                });
            }
        }
        state.rows.clear();
        state.pass = Some(pass);
        ctx.data_mut(|data| data.insert_temp(id, state));
    }
    id
}

pub(crate) struct MenuItem {
    label: egui::WidgetText,
    shortcut: egui::WidgetText,
    checked: Option<bool>,
    wrap: bool,
}

pub(crate) fn menu_item(label: impl Into<egui::WidgetText>) -> MenuItem {
    MenuItem {
        label: label.into(),
        shortcut: "".into(),
        checked: None,
        wrap: false,
    }
}

/// Use the same row for submenus in the compact More menu and folder browser.
pub(crate) fn menu_button(
    ui: &mut egui::Ui,
    label: impl Into<egui::WidgetText>,
    content: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let label: egui::WidgetText = label.into();
    let content = |ui: &mut egui::Ui| {
        ui.set_max_width((ui.ctx().viewport_rect().width() - 32.0).clamp(80.0, 420.0));
        egui::ScrollArea::vertical()
            .max_height((ui.ctx().viewport_rect().height() - 80.0).max(44.0))
            .show(ui, content);
    };
    if egui::containers::menu::is_in_menu(ui) {
        let response = ui.add(menu_item(label).shortcut_text(SubMenuButton::RIGHT_ARROW));
        SubMenu::new().show(ui, &response, content);
        response
    } else {
        ui.menu_button(label, content).response
    }
}

impl MenuItem {
    pub(crate) fn shortcut_text(mut self, shortcut: impl Into<egui::WidgetText>) -> Self {
        self.shortcut = shortcut.into();
        self
    }

    pub(crate) fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    pub(crate) fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }
}

impl egui::Widget for MenuItem {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let navigation = begin_navigation(ui);
        let max_width = (ui.ctx().viewport_rect().width() - 32.0).clamp(80.0, 420.0);
        ui.set_max_width(max_width);
        ui.set_min_width(280.0_f32.min(max_width));
        ui.spacing_mut().item_spacing.y = 2.0;
        let height = if ui.ctx().viewport_rect().width() < 900.0 {
            44.0
        } else {
            28.0
        };
        let width = ui.available_width().min(max_width);
        let label = self.label.clone();
        let response = ui
            .scope(|ui| {
                ui.spacing_mut().interact_size.y = height;
                ui.spacing_mut().button_padding = egui::vec2(8.0, 4.0);
                let check = if self.checked == Some(true) {
                    "✓"
                } else {
                    ""
                };
                let mut button = egui::Button::new((
                    check.atom_size(egui::vec2(14.0, 14.0)),
                    self.label.atom_shrink(true),
                ))
                .shortcut_text(self.shortcut)
                .gap(8.0)
                .min_size(egui::vec2(width, height))
                .frame_when_inactive(false)
                .stroke(egui::Stroke::NONE)
                .corner_radius(3);
                if let Some(checked) = self.checked {
                    button = button.selected(checked);
                }
                if self.wrap {
                    button = button.wrap();
                } else {
                    button = button.truncate();
                }
                button.ui(ui)
            })
            .inner;
        let focus_first = ui.ctx().data_mut(|data| {
            let state = data.get_temp_mut_or_default::<Navigation>(navigation);
            let focus_first = state.focus_first && response.enabled();
            if response.enabled() {
                state.rows.push(response.id);
                state.focus_first = false;
            }
            focus_first
        });
        if focus_first {
            response.request_focus();
        }
        if response.gained_focus() {
            response.scroll_to_me(None);
        }
        // Preserve the full label when a long path/action is truncated.
        response
            .on_hover_text(label.text())
            .on_disabled_hover_text(label.text())
    }
}

#[cfg(test)]
mod tests;
