//! Hosting an addon-owned UI surface, independent of its application or provider.
use super::*;
use crate::ui_theme as theme;
use egui::{Event, Rect, TextureHandle, TextureId};
use focus_addon_support::surface::{Frame, Input};
use std::{collections::HashMap, time::Instant};

#[derive(Default)]
pub(super) struct Surface {
    frame: Option<Frame>,
    textures: HashMap<TextureId, TextureHandle>,
    free: Vec<TextureId>,
    rect: Option<Rect>,
    events: Vec<Event>,
    focused: bool,
    sequence: u64,
    waiting: Option<Instant>,
    theme: Option<crate::ui_theme::Theme>,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn addon(id: &str) -> Addon {
        Addon {
            storage: Default::default(),
            manifest: Manifest {
                id: id.into(),
                name: id.into(),
                panel: focus_addon_sdk::Panel::Right,
                ..Default::default()
            },
            directory: "/unused".into(),
            enabled: true,
            process: None,
            error: None,
            view: View {
                sidebar: vec![focus_addon_sdk::Widget::text("Generic addon")],
                ..Default::default()
            },
            values: Default::default(),
            icon: None,
            working: false,
            incarnation: 0,
            surface: Default::default(),
            seed: Default::default(),
            status: String::new(),
        }
    }
    #[test]
    fn panel_selector_loads_and_reuses_the_addon_icon() {
        let ctx = egui::Context::default();
        let mut host = Addons::default();
        let mut entry = addon("icon-tool");
        entry.directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("addons/github");
        entry.manifest.icon = "icon.png".into();
        host.entries.push(entry);
        let mut texture = None;
        for _ in 0..2 {
            crate::test_frame(&ctx, Default::default(), |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    host.panel_button(ui, "icon-tool", "Icon Tool".into(), true);
                });
            });
            let id = host.entries[0].icon.as_ref().unwrap().id();
            assert_eq!(*texture.get_or_insert(id), id);
        }
    }

    #[test]
    fn background_addons_are_not_listed_as_panels() {
        let mut host = Addons::default();
        let mut background = addon("background");
        background.manifest.panel = focus_addon_sdk::Panel::None;
        host.entries = vec![background, addon("visible")];
        assert_eq!(host.panel_entries().len(), 1);
        assert_eq!(host.panel_entries()[0].0, "visible");
        assert_eq!(host.entries.len(), 2);
    }

    #[test]
    fn right_dock_supports_any_one_both_or_no_addons() {
        let mut host = Addons::default();
        host.entries = vec![addon("first-tool"), addon("second-tool")];
        let ctx = egui::Context::default();
        let mut width = 360.0;
        let mut selected = None;
        let mut remaining = Vec::new();
        let mut visible_width = width;
        for enabled in [[true, false], [true, true], [false, true], [false, false]] {
            for (a, on) in host.entries.iter_mut().zip(enabled) {
                a.enabled = on;
            }
            for _ in 0..3 {
                let _ = crate::test_frame(
                    &ctx,
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1000.0, 700.0),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        host.right_panel(ui, &mut width, &mut selected);
                        egui::CentralPanel::default().show(ui, |ui| {
                            remaining.push(ui.available_width());
                        });
                    },
                );
            }
            if enabled.into_iter().any(|on| on) {
                visible_width = width;
            } else {
                assert_eq!(width, visible_width);
            }
        }
        assert!((remaining[2] - remaining[5]).abs() < 2.0);
        assert!((remaining[5] - remaining[8]).abs() < 2.0);
        assert!(remaining[11] > remaining[8] + 250.0);
        assert!(selected.is_none());
    }
    #[test]
    fn right_surface_owns_input_only_after_a_click_inside() {
        let mut host = Addons::default();
        host.entries.push(addon("any-tool"));
        host.entries[0].surface.rect = Some(Rect::from_min_max(
            egui::pos2(600.0, 0.0),
            egui::pos2(1000.0, 700.0),
        ));
        let click = |pos| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        };
        let save = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
        let save_pressed = Event::Key {
            key: save.logical_key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND | egui::Modifiers::MAC_CMD,
        };
        let mut input = egui::RawInput {
            events: vec![
                click(egui::pos2(700.0, 300.0)),
                Event::Text("addon draft".into()),
                Event::Copy,
                save_pressed.clone(),
            ],
            ..Default::default()
        };
        host.route_input(&mut input, &[save]);
        assert!(input.events.contains(&save_pressed));
        assert!(!host.entries[0].surface.events.contains(&save_pressed));
        assert!(
            !input
                .events
                .iter()
                .any(|e| matches!(e, Event::Text(_) | Event::Copy))
        );
        assert!(
            host.entries[0]
                .surface
                .events
                .contains(&Event::Text("addon draft".into()))
        );
        host.entries[0].surface.events.clear();
        let mut input = egui::RawInput {
            events: vec![
                click(egui::pos2(100.0, 300.0)),
                Event::Text("editor text".into()),
            ],
            ..Default::default()
        };
        host.route_input(&mut input, &[]);
        assert!(input.events.contains(&Event::Text("editor text".into())));
        assert!(
            !host.entries[0]
                .surface
                .events
                .iter()
                .any(|e| matches!(e, Event::Text(_)))
        );
    }

    #[test]
    fn left_surface_keeps_its_hit_area_and_receives_clicks_and_focus() {
        let ctx = egui::Context::default();
        let mut host = Addons::default();
        let mut left = addon("agents");
        left.manifest.panel = focus_addon_sdk::Panel::Left;
        let left_rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(260.0, 550.0));
        left.surface.rect = Some(left_rect);
        host.entries.push(left);
        crate::test_frame(&ctx, egui::RawInput::default(), |root| {
            host.right_panel(root, &mut 300.0, &mut None);
        });
        assert_eq!(host.entries[0].surface.rect, Some(left_rect));

        let mut right = addon("right-tool");
        right.surface.rect = Some(Rect::from_min_size(
            egui::pos2(600.0, 0.0),
            egui::vec2(250.0, 550.0),
        ));
        right.surface.focused = true;
        host.entries.push(right);

        let panel_context = egui::Context::default();
        let mut checked = false;
        let mut checkbox = Rect::NOTHING;
        let draw = |sequence, events, checked: &mut bool, checkbox: &mut Rect| {
            focus_addon_support::surface::render(
                &panel_context,
                Input {
                    generation: 1,
                    sequence,
                    input: egui::RawInput {
                        screen_rect: Some(left_rect),
                        focused: true,
                        events,
                        ..Default::default()
                    },
                    pixels_per_point: 1.0,
                    theme: None,
                },
                "ready".into(),
                |ui| *checkbox = ui.checkbox(checked, "Show finished jobs").rect,
            );
        };
        draw(0, vec![], &mut checked, &mut checkbox);
        let pos = checkbox.center();
        let button = |pressed| Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Default::default(),
        };
        let before = Event::Text("right panel".into());
        let after = Event::Text("agents".into());
        let mut raw = egui::RawInput {
            events: vec![
                before.clone(),
                Event::PointerMoved(pos),
                button(true),
                after.clone(),
            ],
            ..Default::default()
        };
        host.route_input(&mut raw, &[]);
        assert!(host.entries[1].surface.events.contains(&before));
        assert!(host.entries[0].surface.events.contains(&after));
        assert!(!host.entries[1].surface.events.contains(&after));
        assert!(!raw.events.contains(&before) && !raw.events.contains(&after));
        draw(
            1,
            std::mem::take(&mut host.entries[0].surface.events),
            &mut checked,
            &mut checkbox,
        );

        raw.events = vec![button(false)];
        host.route_input(&mut raw, &[]);
        draw(
            2,
            std::mem::take(&mut host.entries[0].surface.events),
            &mut checked,
            &mut checkbox,
        );
        assert!(checked, "the release should reach the left panel checkbox");

        host.hide_surfaces_except(&["right-tool"]);
        assert!(host.entries[0].surface.rect.is_none());
        assert!(!host.entries[0].surface.focused);
        raw.events = vec![button(true), Event::Text("editor".into())];
        host.route_input(&mut raw, &[]);
        assert_eq!(raw.events.len(), 2);
    }

    #[test]
    fn fullscreen_addons_fit_phone_width_and_hidden_surfaces_release_input() {
        let mut host = Addons::default();
        host.entries = vec![addon("first-tool"), addon("second-tool")];
        host.entries[0]
            .values
            .insert("draft".into(), "keep this".into());
        let ctx = egui::Context::default();
        crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
        for width in [320.0, 390.0] {
            let _ = crate::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 600.0),
                    )),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default()
                        .show(root, |ui| host.right_content(ui, "first-tool"));
                    assert!(ctx.globally_used_rect().right() <= width + 1.0);
                },
            );
        }
        host.entries[0].surface.rect = Some(Rect::EVERYTHING);
        host.entries[0].surface.focused = true;
        host.entries[1].surface.rect = Some(Rect::EVERYTHING);
        host.hide_surfaces_except(&["second-tool"]);
        assert!(host.entries[0].surface.rect.is_none());
        assert!(!host.entries[0].surface.focused);
        assert!(host.entries[1].surface.rect.is_some());
        let mut raw = egui::RawInput {
            events: vec![Event::Text("must reach editor".into())],
            ..Default::default()
        };
        host.route_input(&mut raw, &[]);
        assert_eq!(raw.events.len(), 1);
        assert!(host.entries[0].surface.events.is_empty());
        assert_eq!(host.entries[0].values["draft"], "keep this");
        host.entries[0].enabled = false;
        assert_eq!(host.panel_entries().len(), 1);
        assert_eq!(host.panel_entries()[0].0, "second-tool");
    }
    #[test]
    fn appearance_switch_updates_an_open_addon_surface() {
        use egui::Color32;
        use theme::Appearance;
        let editor = egui::Context::default();
        let addon = egui::Context::default();
        let mut surface = Surface::default();
        for (sequence, (appearance, panel)) in [
            (Appearance::Light, Color32::from_rgb(0xf3, 0xf6, 0xf8)),
            (Appearance::Glacier, Color32::from_rgb(0xf8, 0xfa, 0xfc)),
            (Appearance::Linen, Color32::from_rgb(0xf8, 0xf6, 0xf1)),
        ]
        .into_iter()
        .enumerate()
        {
            theme::apply(&editor, appearance);
            assert_eq!(editor.global_style().visuals.panel_fill, panel);
            let input = Input {
                generation: 1,
                sequence: sequence as u64,
                input: egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 600.0),
                    )),
                    ..Default::default()
                },
                pixels_per_point: 1.0,
                theme: Some(theme::current(&editor)),
            };
            let input = serde_json::from_slice(&serde_json::to_vec(&input).unwrap()).unwrap();
            let frame = focus_addon_support::surface::render(&addon, input, "ready".into(), |ui| {
                assert_eq!(theme::colors(ui).panel, panel);
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.label("Open addon");
                });
            });
            assert!(
                frame
                    .meshes
                    .iter()
                    .any(|(_, mesh)| { mesh.vertices.iter().any(|vertex| vertex.color == panel) })
            );
            surface.accept(&editor, frame).unwrap();
        }
    }

    #[test]
    fn workspace_changes_retain_textures_but_clear_old_content() {
        let ctx = egui::Context::default();
        let mut host = Surface::default();
        let frame = focus_addon_support::surface::render(
            &ctx,
            Input {
                generation: 1,
                sequence: 1,
                pixels_per_point: 1.0,
                theme: None,
                input: egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 600.0),
                    )),
                    ..Default::default()
                },
            },
            "Ready".into(),
            |ui| {
                ui.label("First workspace");
            },
        );
        let hostctx = egui::Context::default();
        host.accept(&hostctx, frame).unwrap();
        assert!(!host.textures.is_empty());
        host.workspace_changed();
        assert!(host.frame.is_none());
        assert!(!host.textures.is_empty());
    }
}
impl Surface {
    pub fn flush_input(&mut self, process: &Process, generation: u64) {
        if self.events.is_empty() {
            return;
        }
        if let Some(rect) = self.rect {
            self.sequence += 1;
            let input = egui::RawInput {
                screen_rect: Some(rect),
                events: std::mem::take(&mut self.events),
                focused: self.focused,
                ..Default::default()
            };
            let _ = process.send(Message::notification(
                "surface.input",
                Input {
                    generation,
                    sequence: self.sequence,
                    input,
                    pixels_per_point: 1.0,
                    theme: self.theme.clone(),
                },
            ));
        }
    }
    pub fn workspace_changed(&mut self) {
        self.frame = None;
        self.events.clear();
        self.focused = false;
        self.waiting = None;
    }
    pub fn accept(&mut self, ctx: &egui::Context, mut frame: Frame) -> Result<(), String> {
        self.resources(ctx, &frame)?;
        for command in frame.output.commands.drain(..) {
            match command {
                egui::OutputCommand::CopyText(text) => ctx.copy_text(text),
                egui::OutputCommand::OpenUrl(url)
                    if reqwest::Url::parse(&url.url)
                        .is_ok_and(|u| matches!(u.scheme(), "http" | "https")) =>
                {
                    ctx.open_url(url)
                }
                _ => (),
            }
        }
        self.free = frame.free.clone();
        self.waiting = None;
        self.frame = Some(frame);
        Ok(())
    }
    pub fn resources(&mut self, ctx: &egui::Context, frame: &Frame) -> Result<(), String> {
        for id in self.free.drain(..) {
            self.textures.remove(&id);
        }
        for texture in &frame.textures {
            let image = texture.decode()?;
            if let Some(pos) = texture.pos {
                self.textures
                    .get_mut(&texture.id)
                    .ok_or("Addon sent a partial update for an unknown texture")?
                    .set_partial(pos, image, texture.options);
            } else {
                self.textures.insert(
                    texture.id,
                    ctx.load_texture("addon-surface", image, texture.options),
                );
            }
        }
        self.free = frame.free.clone();
        Ok(())
    }
    pub fn state(&self) -> &str {
        self.frame
            .as_ref()
            .map_or("Connecting", |f| f.state.as_str())
    }
    pub(super) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        process: &Process,
        generation: u64,
    ) -> Result<(), String> {
        let rect = ui.available_rect_before_wrap();
        self.theme = Some(crate::ui_theme::current(ui.ctx()));
        self.rect = Some(rect);
        ui.allocate_rect(rect, egui::Sense::hover());
        if let Some(frame) = &self.frame {
            if ui.rect_contains_pointer(rect) {
                ui.ctx().set_cursor_icon(frame.output.cursor_icon);
            }
            if self.focused {
                ui.ctx().output_mut(|output| output.ime = frame.output.ime);
            }
            for (clip, mesh) in &frame.meshes {
                if let Some(texture) = self.textures.get(&mesh.texture_id) {
                    let mut mesh = mesh.clone();
                    mesh.texture_id = texture.id();
                    ui.painter()
                        .with_clip_rect(clip.intersect(rect))
                        .add(egui::Shape::mesh(mesh));
                }
            }
        } else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Connecting…",
                egui::FontId::proportional(14.0),
                theme::colors(ui).muted,
            );
        }
        if self
            .waiting
            .is_some_and(|time| time.elapsed() > Duration::from_secs(10))
        {
            return Err("Addon stopped responding. Use Restart to reconnect.".into());
        }
        if self.waiting.is_none() {
            self.sequence += 1;
            let input = ui.input(|i| egui::RawInput {
                screen_rect: Some(rect),
                time: Some(i.time),
                predicted_dt: i.predicted_dt,
                events: std::mem::take(&mut self.events),
                focused: self.focused,
                ..Default::default()
            });
            process.send(Message::notification(
                "surface.input",
                Input {
                    generation,
                    sequence: self.sequence,
                    input,
                    pixels_per_point: ui.ctx().pixels_per_point(),
                    theme: self.theme.clone(),
                },
            ))?;
            self.waiting = Some(Instant::now());
        }
        ui.ctx().request_repaint_after(Duration::from_millis(33));
        Ok(())
    }
}

impl Addons {
    pub fn hide_surfaces_except(&mut self, visible: &[&str]) {
        for addon in &mut self.entries {
            if !addon.enabled
                || addon.error.is_some()
                || !visible.contains(&addon.manifest.id.as_str())
            {
                if addon.surface.focused {
                    addon.surface.focused = false;
                    addon.surface.events.push(Event::WindowFocused(false));
                    if let Some(process) = &addon.process {
                        addon.surface.flush_input(process, self.context.generation);
                    }
                }
                addon.surface.rect = None;
                addon.surface.events.clear();
            }
        }
    }

    pub fn route_input(
        &mut self,
        raw: &mut egui::RawInput,
        host_shortcuts: &[egui::KeyboardShortcut],
    ) {
        raw.events.retain(|event| {
            if host_shortcuts
                .iter()
                .any(|shortcut| crate::editor::shortcuts::matches(event, *shortcut))
            {
                return true;
            }
            let press = match event {
                Event::PointerButton {
                    pos, pressed: true, ..
                } => Some(*pos),
                _ => None,
            };
            let target = press.and_then(|pos| {
                self.entries.iter().position(|addon| {
                    addon.enabled && addon.surface.rect.is_some_and(|rect| rect.contains(pos))
                })
            });
            let keyboard = matches!(
                event,
                Event::Key { .. }
                    | Event::Text(_)
                    | Event::Paste(_)
                    | Event::Copy
                    | Event::Cut
                    | Event::Ime(_)
                    | Event::ModifiersChanged(_)
            );
            let pointer = matches!(
                event,
                Event::PointerMoved(_)
                    | Event::PointerButton { .. }
                    | Event::Touch { .. }
                    | Event::PointerGone
                    | Event::MouseWheel { .. }
            );
            let mut consumed = false;
            for (index, addon) in self.entries.iter_mut().enumerate() {
                let surface = &mut addon.surface;
                if !addon.enabled || surface.rect.is_none() {
                    continue;
                }
                if press.is_some() {
                    let focused = target == Some(index);
                    if !focused && surface.focused {
                        surface.events.push(Event::WindowFocused(false));
                    }
                    surface.focused = focused;
                } else if matches!(event, Event::WindowFocused(false)) {
                    surface.focused = false;
                }
                let keyboard_for_surface = keyboard && surface.focused;
                // Continue sending releases and motion so drags can end outside the panel.
                if keyboard_for_surface
                    || (pointer && (press.is_none() || target == Some(index)))
                    || matches!(event, Event::WindowFocused(_))
                {
                    surface.events.push(event.clone());
                }
                consumed |= keyboard_for_surface;
            }
            !consumed
        });
    }

    pub fn take_assistant_reveal(&mut self) -> Option<String> {
        self.assistants.reveal.take()
    }

    pub fn right_panel(
        &mut self,
        root: &mut egui::Ui,
        width: &mut f32,
        selected: &mut Option<String>,
    ) {
        if let Some(id) = self.take_assistant_reveal() {
            *selected = Some(id);
        }
        let available: Vec<_> = self
            .entries
            .iter()
            .filter(|a| a.enabled && a.manifest.panel == focus_addon_sdk::Panel::Right)
            .map(|a| a.manifest.id.clone())
            .collect();
        for addon in &mut self.entries {
            if addon.manifest.panel == focus_addon_sdk::Panel::Right {
                addon.surface.rect = None;
            }
        }
        if available.is_empty() {
            *selected = None;
            return;
        }
        if !selected.as_ref().is_some_and(|id| available.contains(id)) {
            *selected = available.first().cloned();
        }
        let response = egui::Panel::right("addon_right_dock")
            .resizable(true)
            .default_size(*width)
            .size_range(260.0..=700.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::colors(root).panel)
                    .stroke(egui::Stroke::new(1.0, theme::colors(root).border_strong))
                    .inner_margin(8),
            )
            .show(root, |ui| {
                if available.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        for id in &available {
                            let addon = self.entries.iter().find(|a| &a.manifest.id == id).unwrap();
                            let label = format!(
                                "{} · {}",
                                addon.manifest.name,
                                if addon.status.is_empty() {
                                    addon.surface.state()
                                } else {
                                    &addon.status
                                }
                            );
                            if self
                                .panel_button(ui, id, label, selected.as_ref() == Some(id))
                                .clicked()
                            {
                                *selected = Some(id.clone());
                            }
                        }
                    });
                    ui.separator();
                }
                let id = selected.as_ref().unwrap().clone();
                self.right_content(ui, &id);
            });
        *width = response.response.rect.width().max(260.0);
    }

    pub fn right_content(&mut self, ui: &mut egui::Ui, id: &str) {
        let addon = self
            .entries
            .iter_mut()
            .find(|a| a.manifest.id == id && a.enabled);
        let Some(addon) = addon else { return };
        if let Some(error) = &addon.error {
            ui.colored_label(theme::colors(ui).error, error);
            if ui
                .add(focus_addon_support::ui_theme::control_button("Restart"))
                .clicked()
            {
                addon.error = None;
                addon.process = None;
            }
            return;
        }
        if addon.manifest.ui == focus_addon_sdk::Presentation::Surface {
            if let Some(process) = &addon.process {
                if let Err(error) = addon.surface.draw(ui, process, self.context.generation) {
                    addon.error = Some(error);
                    addon.process = None;
                }
            }
        } else {
            let mut action = None;
            egui::ScrollArea::vertical()
                .id_salt(("addon-right", &id))
                .show(ui, |ui| {
                    widgets::render(
                        ui,
                        &addon.view.sidebar,
                        &mut addon.values,
                        &mut self.cache,
                        &mut action,
                        addon.working,
                    )
                });
            if let Some(action) = action {
                self.action(id, action);
            }
        }
    }
}
