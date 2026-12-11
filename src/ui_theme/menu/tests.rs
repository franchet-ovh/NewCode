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
