//! Application focus and clipboard policy; the terminal widget encodes all other input.
use super::EditorApp;
use eframe::egui::{self, Event};

pub(super) fn terminal_id() -> egui::Id {
    egui::Id::new("shell_terminal_surface")
}
pub(super) fn focused(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<egui::Id>(terminal_id().with("widget")))
        .is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)))
}
pub(super) fn release_focus(ctx: &egui::Context) {
    let id = terminal_id();
    let widget = ctx.data_mut(|data| {
        let widget = data.get_temp::<egui::Id>(id.with("widget"));
        data.remove::<egui::Id>(id.with("widget"));
        data.remove::<egui::Rect>(id.with("rect"));
        widget
    });
    if let Some(widget) = widget {
        ctx.memory_mut(|memory| memory.surrender_focus(widget));
    }
}

impl EditorApp {
    pub(crate) fn terminal_focused(&self, ctx: &egui::Context) -> bool {
        self.bottom_tab == super::logs::Tab::Terminal && focused(ctx)
    }

    pub(super) fn route_terminal_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.bottom_tab != super::logs::Tab::Terminal || !raw.focused {
            return;
        }
        let id = terminal_id();
        let rect = ctx.data(|data| data.get_temp::<egui::Rect>(id.with("rect")));
        let widget_id = ctx.data(|data| data.get_temp::<egui::Id>(id.with("widget")));
        // A dropdown or dialog can cover part of the terminal surface.
        let widget_layer =
            widget_id.and_then(|id| ctx.read_response(id).map(|response| response.layer_id));
        let hits_terminal = |pos| {
            rect.is_some_and(|rect| rect.contains(pos)) && ctx.layer_id_at(pos) == widget_layer
        };
        // Take focus on press so egui's focus filter is established before the first Tab.
        if raw.events.iter().any(|event| {
            matches!(event,
            Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. }
            if hits_terminal(*pos))
        }) {
            if let Some(id) = widget_id {
                ctx.memory_mut(|memory| memory.request_focus(id));
            }
        }
        if !focused(ctx) {
            return;
        }
        let Some(Ok(terminal)) = self.terminals.get_mut(self.active_terminal) else {
            return;
        };
        let is_mac = ctx.os().is_mac();
        let mut owned = true;
        let mut modifiers = ctx.input(|input| input.modifiers);
        raw.events.retain_mut(|event| {
            if let Event::Key {
                modifiers: current, ..
            }
            | Event::ModifiersChanged(current) = event
            {
                modifiers = *current;
            }
            match event {
                Event::PointerButton {
                    pos, pressed: true, ..
                } if !hits_terminal(*pos) => owned = false,
                Event::WindowFocused(false) => owned = false,
                _ => {}
            }
            if !owned {
                return true;
            }
            match event {
                Event::Ime(egui::ImeEvent::Commit(text)) => {
                    *event = Event::Text(text.clone());
                    true
                }
                // A Linux host's terminal widget treats an empty copy as Ctrl+C.
                Event::Copy | Event::Cut if is_mac => {
                    if let Some(text) = terminal
                        .view
                        .selected_text()
                        .filter(|text| !text.is_empty())
                    {
                        ctx.copy_text(text);
                    }
                    false
                }
                // Preserve the app's existing Ctrl+C interrupt, even with a selection.
                Event::Copy if !modifiers.shift => {
                    *event = control_key(egui::Key::C);
                    true
                }
                Event::Cut if !modifiers.shift => {
                    *event = control_key(egui::Key::X);
                    true
                }
                Event::Key {
                    key: egui::Key::C,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.ctrl && modifiers.shift => {
                    if let Some(text) = terminal.view.selected_text() {
                        ctx.copy_text(text);
                    }
                    false
                }
                Event::Key {
                    key: egui::Key::V,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.ctrl && modifiers.shift => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                    false
                }
                _ => true,
            }
        });
    }
}

fn control_key(key: egui::Key) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::CTRL,
    }
}
