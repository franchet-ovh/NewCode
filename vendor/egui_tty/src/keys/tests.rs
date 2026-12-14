use super::*;

#[test]
fn letters_map_to_their_physical_key() {
    assert_eq!(vt_key(UiKey::C), Some(VtKey::C));
    assert_eq!(unshifted_codepoint(VtKey::C), Some('c'));
}

#[test]
fn shift_that_made_the_character_is_consumed_by_it() {
    // `?` is shift and the `/` key, and the character is the whole of what shift did.
    assert!(shift_was_consumed(Mods::SHIFT, Some('/'), Some("?")));
    assert!(shift_was_consumed(Mods::SHIFT, Some('a'), Some("A")));
}

#[test]
fn shift_that_changed_nothing_is_still_the_programs_to_see() {
    // Tab types nothing, so shift-tab is a chord rather than a character.
    assert!(!shift_was_consumed(Mods::SHIFT, None, None));
    // A key whose character is the same either way did not spend shift on it.
    assert!(!shift_was_consumed(Mods::SHIFT, Some('/'), Some("/")));
    // And without shift there is nothing to consume.
    assert!(!shift_was_consumed(Mods::empty(), Some('/'), Some("?")));
}

#[test]
fn shifted_punctuation_maps_back_to_its_unshifted_key() {
    assert_eq!(vt_key(UiKey::Questionmark), Some(VtKey::Slash));
    assert_eq!(vt_key(UiKey::Pipe), Some(VtKey::Backslash));
    assert_eq!(vt_key(UiKey::Colon), Some(VtKey::Semicolon));
    assert_eq!(vt_key(UiKey::Plus), Some(VtKey::Equal));
}

#[test]
fn command_is_super_unless_it_is_already_control() {
    let command = egui::Modifiers {
        command: true,
        ..Default::default()
    };
    assert!(vt_mods(command).contains(Mods::SUPER));

    // On Linux and Windows egui sets both for the same physical Ctrl press.
    let ctrl = egui::Modifiers {
        ctrl: true,
        command: true,
        ..Default::default()
    };
    assert!(vt_mods(ctrl).contains(Mods::CTRL));
    assert!(!vt_mods(ctrl).contains(Mods::SUPER));
}

#[test]
fn modifier_presses_are_recognised_as_such() {
    assert!(is_modifier_key(VtKey::ControlLeft));
    assert!(!is_modifier_key(VtKey::A));
}
