use eframe::egui::{self, Event, Key, KeyboardShortcut, Modifiers};

pub(super) const SAVE: KeyboardShortcut = command(Key::S);
pub(super) const FIND: KeyboardShortcut = command(Key::F);
pub(super) const CLOSE: KeyboardShortcut = command(Key::W);

pub(super) const fn command(key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND, key)
}

pub(crate) fn matches(event: &Event, shortcut: KeyboardShortcut) -> bool {
    matches!(event, Event::Key { key, pressed: true, modifiers, .. }
        if *key == shortcut.logical_key && modifiers.matches_exact(shortcut.modifiers))
}

pub(super) fn consume(ctx: &egui::Context, shortcut: KeyboardShortcut) -> bool {
    ctx.input_mut(|input| {
        let before = input.events.len();
        input.events.retain(|event| !matches(event, shortcut));
        before != input.events.len()
    })
}
