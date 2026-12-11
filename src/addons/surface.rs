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
mod tests;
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
