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
mod tests {
    use super::*;

    struct Menu {
        ctx: egui::Context,
        size: egui::Vec2,
        opener: Option<egui::Response>,
        rows: Vec<egui::Response>,
        activated: usize,
        filter: Option<String>,
        filter_response: Option<egui::Response>,
        submenu: bool,
        nested_response: Option<egui::Response>,
    }

    impl Menu {
        fn new(appearance: super::super::Appearance, size: egui::Vec2) -> Self {
            let ctx = egui::Context::default();
            super::super::apply(&ctx, appearance);
            let mut menu = Self {
                ctx,
                size,
                opener: None,
                rows: vec![],
                activated: 0,
                filter: None,
                filter_response: None,
                submenu: false,
                nested_response: None,
            };
            menu.frame(vec![]);
            menu.frame(vec![]);
            menu
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            let entries = [
                (true, "Copy", "Ctrl+C", None),
                (false, "Unavailable", "Ctrl+V", None),
                (true, "Nord Dark", "", Some(true)),
                (
                    true,
                    "A very long file or container name that must fit in a narrow window",
                    "",
                    None,
                ),
            ];
            crate::test_frame(
                &self.ctx,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size)),
                    events,
                    ..Default::default()
                },
                |root| {
                    self.rows.clear();
                    self.nested_response = None;
                    egui::CentralPanel::default().show(root, |ui| {
                        self.opener = Some(menu_button(ui, "Menu", |ui| {
                            if let Some(filter) = &mut self.filter {
                                let response = ui.text_edit_singleline(filter);
                                if self
                                    .filter_response
                                    .as_ref()
                                    .is_none_or(|old| !old.enabled())
                                {
                                    response.request_focus();
                                }
                                self.filter_response = Some(response);
                            }
                            for (enabled, label, shortcut, checked) in entries {
                                let mut item = menu_item(label).shortcut_text(shortcut);
                                if let Some(checked) = checked {
                                    item = item.checked(checked);
                                }
                                let response = ui.add_enabled(enabled, item);
                                if response.clicked() {
                                    self.activated += 1;
                                    ui.close();
                                }
                                self.rows.push(response);
                            }
                            if self.submenu {
                                let response = menu_button(ui, "Nested", |ui| {
                                    let response = ui.add(menu_item("Nested action"));
                                    if response.clicked() {
                                        self.activated += 1;
                                        ui.close();
                                    }
                                    self.nested_response = Some(response);
                                });
                                self.rows.push(response);
                            }
                        }));
                        let _ = ui.button("Outside");
                    });
                },
            )
        }

        fn key(&mut self, key: egui::Key) {
            self.key_with_modifiers(key, egui::Modifiers::NONE);
        }

        fn key_with_modifiers(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
            for pressed in [true, false] {
                self.frame(vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                }]);
            }
        }

        fn click(&mut self, pos: egui::Pos2) {
            for pressed in [true, false] {
                self.frame(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            self.frame(vec![]);
        }

        fn open(&mut self) {
            self.click(self.opener.as_ref().unwrap().rect.center());
            self.frame(vec![]);
            assert_eq!(self.rows.len(), if self.submenu { 5 } else { 4 });
        }
    }

    #[test]
    fn menu_rows_align_labels_and_shortcuts_and_fit_both_themes() {
        for appearance in [
            super::super::Appearance::Light,
            super::super::Appearance::Dark,
        ] {
            for size in [egui::vec2(1280.0, 800.0), egui::vec2(320.0, 480.0)] {
                let mut menu = Menu::new(appearance, size);
                menu.open();
                let output = menu.frame(vec![]);
                let text_rect = |label: &str| {
                    output
                        .shapes
                        .iter()
                        .find_map(|shape| {
                            if let egui::Shape::Text(text) = &shape.shape {
                                if text.galley.job.text == label {
                                    return Some(egui::Rect::from_min_size(
                                        text.pos,
                                        text.galley.size(),
                                    ));
                                }
                            }
                            None
                        })
                        .unwrap_or_else(|| panic!("missing {label}"))
                };
                let copy = text_rect("Copy");
                let unavailable = text_rect("Unavailable");
                let checked = text_rect("Nord Dark");
                assert!(
                    (copy.left() - unavailable.left()).abs() < 1.0,
                    "Copy: {copy:?}, unavailable: {unavailable:?}, checked: {checked:?}"
                );
                assert!((copy.left() - checked.left()).abs() < 1.0);
                assert!((text_rect("Ctrl+C").right() - text_rect("Ctrl+V").right()).abs() < 1.0);
                assert!(text_rect("✓").right() < checked.left());
                assert!(!menu.rows[1].enabled());
                for row in &menu.rows {
                    assert!(
                        row.rect.right() <= size.x && row.rect.left() >= 0.0,
                        "{size:?}: {:?}",
                        row.rect
                    );
                    assert!(row.rect.height() >= if size.x < 900.0 { 44.0 } else { 28.0 });
                    assert!((row.rect.width() - menu.rows[0].rect.width()).abs() < 1.0);
                }
                // Menu backgrounds are flat while ordinary controls retain their frame.
                let row = menu.rows[0].rect;
                assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Rect(rect) if rect.rect == row && rect.stroke.width > 0.0)));
            }
        }
    }

    #[test]
    fn menu_keyboard_activation_skips_disabled_rows_and_dismisses() {
        let mut menu = Menu::new(super::super::Appearance::Light, egui::vec2(1280.0, 800.0));
        menu.opener.as_ref().unwrap().request_focus();
        menu.key(egui::Key::Enter);
        assert_eq!(menu.rows.len(), 4, "Enter should open the focused menu");
        assert!(
            menu.rows[0].has_focus(),
            "Opening should focus the first action"
        );
        menu.key(egui::Key::ArrowDown);
        assert!(menu.rows[2].has_focus(), "Down should skip disabled rows");
        menu.key(egui::Key::ArrowUp);
        assert!(menu.rows[0].has_focus());
        menu.key(egui::Key::ArrowUp);
        assert!(menu.rows[3].has_focus(), "Up should wrap within the menu");
        menu.key(egui::Key::ArrowDown);
        assert!(menu.rows[0].has_focus());
        menu.key(egui::Key::Tab);
        assert!(menu.rows[2].has_focus());
        menu.key_with_modifiers(egui::Key::Tab, egui::Modifiers::SHIFT);
        assert!(menu.rows[0].has_focus());
        menu.key(egui::Key::Enter);
        menu.frame(vec![]);
        assert_eq!(menu.activated, 1);
        assert!(menu.rows.is_empty());
        menu.open();
        menu.key(egui::Key::Escape);
        menu.frame(vec![]);
        assert!(menu.rows.is_empty());
        menu.open();
        menu.click(egui::pos2(700.0, 500.0));
        assert!(menu.rows.is_empty());
        assert_eq!(menu.activated, 1);
        menu.open();
        menu.key(egui::Key::Tab);
        menu.key(egui::Key::Space);
        menu.frame(vec![]);
        assert_eq!(menu.activated, 2);
        assert!(menu.rows.is_empty());
    }

    #[test]
    fn menu_mouse_activation_preserves_disabled_state() {
        let mut menu = Menu::new(super::super::Appearance::Dark, egui::vec2(320.0, 480.0));
        menu.open();
        let disabled = menu.rows[1].rect.center();
        menu.click(disabled);
        assert_eq!(menu.activated, 0);
        // egui closes on any menu click, including a disabled row.
        if menu.rows.is_empty() {
            menu.open();
        }
        let action = menu.rows[2].rect.center();
        menu.click(action);
        assert_eq!(menu.activated, 1);
        assert!(menu.rows.is_empty());
    }

    #[test]
    fn menu_scrolls_keyboard_focus_into_view_in_short_windows() {
        let mut menu = Menu::new(super::super::Appearance::Dark, egui::vec2(320.0, 240.0));
        menu.open();
        menu.key(egui::Key::ArrowDown);
        menu.key(egui::Key::ArrowDown);
        for _ in 0..30 {
            menu.frame(vec![]);
        }
        assert!(menu.rows[3].has_focus());
        assert!(menu.rows[3].rect.bottom() <= menu.size.y);
        assert!(menu.ctx.globally_used_rect().bottom() <= menu.size.y);
    }

    #[test]
    fn menu_search_field_keeps_focus_and_tabs_into_the_first_action() {
        let mut menu = Menu::new(super::super::Appearance::Light, egui::vec2(1280.0, 800.0));
        menu.filter = Some(String::new());
        menu.open();
        assert!(menu.filter_response.as_ref().unwrap().has_focus());
        menu.key(egui::Key::ArrowDown);
        assert!(menu.filter_response.as_ref().unwrap().has_focus());
        menu.key(egui::Key::Tab);
        assert!(menu.rows[0].has_focus());
        menu.key(egui::Key::ArrowDown);
        assert!(menu.rows[2].has_focus());
    }

    #[test]
    fn menu_keyboard_enters_submenus_and_activation_dismisses_the_whole_menu() {
        let mut menu = Menu::new(super::super::Appearance::Dark, egui::vec2(320.0, 480.0));
        menu.submenu = true;
        menu.open();
        menu.key(egui::Key::ArrowUp);
        assert!(menu.rows[4].has_focus());
        menu.key(egui::Key::Enter);
        assert!(menu.nested_response.as_ref().unwrap().has_focus());
        menu.key(egui::Key::ArrowDown);
        assert!(menu.nested_response.as_ref().unwrap().has_focus());
        menu.key(egui::Key::Enter);
        menu.frame(vec![]);
        assert_eq!(menu.activated, 1);
        assert!(menu.rows.is_empty());
    }
}
