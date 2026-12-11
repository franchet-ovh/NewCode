use super::*;
use libghostty_vt::{TerminalOptions, render::RenderState};

fn terminal() -> Terminal<'static, 'static> {
    Terminal::new(TerminalOptions {
        cols: 10,
        rows: 4,
        max_scrollback: 10,
    })
    .expect("expected a terminal")
}

/// What the widget would actually paint with, which is not the same question as what the
/// terminal was set to: unset colors are resolved to the emulator's own here.
fn drawn(terminal: &mut Terminal<'_, '_>) -> Scheme {
    let mut state = RenderState::new().expect("expected a render state");
    let snapshot = state.update(terminal).expect("expected a snapshot");
    emulator_scheme(&snapshot.colors().expect("expected colors"))
}

fn same(left: RgbColor, right: RgbColor) -> bool {
    (left.r, left.g, left.b) == (right.r, right.g, right.b)
}

/// WCAG relative luminance, which is what a contrast ratio is built out of.
fn luminance(color: RgbColor) -> f64 {
    let channel = |value: u8| {
        let value = f64::from(value) / 255.0;
        if value <= 0.03928 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

fn contrast(a: RgbColor, b: RgbColor) -> f64 {
    let (high, low) = {
        let (a, b) = (luminance(a), luminance(b));
        if a > b { (a, b) } else { (b, a) }
    };
    (high + 0.05) / (low + 0.05)
}

/// The whole point of the light scheme: everything a program can ask to be drawn in has
/// to stay legible against the paper it lands on. 4.5:1 is what accessibility guidance
/// asks of body text.
#[test]
fn every_light_color_is_readable_on_the_light_background() {
    let mut terminal = terminal();
    let emulator = drawn(&mut terminal);
    apply(&mut terminal, &emulator, ColorScheme::Light).expect("expected the light colors");

    let light = drawn(&mut terminal);
    assert!(
        contrast(light.foreground, light.background) >= 4.5,
        "plain text: {:.2}:1",
        contrast(light.foreground, light.background)
    );
    for (index, _) in LIGHT_ANSI {
        let color = light.palette.0[usize::from(index.0)];
        let ratio = contrast(color, light.background);
        assert!(
            ratio >= 4.5,
            "palette entry {} only reaches {ratio:.2}:1",
            index.0
        );
    }
}

/// Light and then dark again must not leave a shell drawing its text in the same color as
/// its background: the emulator does not take `None` to mean "back to your own colors".
#[test]
fn a_round_trip_through_light_puts_the_dark_colors_back_exactly() {
    let mut terminal = terminal();
    let emulator = drawn(&mut terminal);

    apply(&mut terminal, &emulator, ColorScheme::Light).expect("expected the light colors");
    let light = drawn(&mut terminal);
    assert!(
        !same(light.foreground, emulator.foreground),
        "the light scheme really did change something"
    );

    apply(&mut terminal, &emulator, ColorScheme::Dark).expect("expected the dark colors back");
    let back = drawn(&mut terminal);

    assert!(same(back.foreground, emulator.foreground), "text");
    assert!(same(back.background, emulator.background), "background");
    assert!(
        same(
            back.palette.0[usize::from(PaletteIndex::RED.0)],
            emulator.palette.0[usize::from(PaletteIndex::RED.0)]
        ),
        "and the palette with them"
    );
    assert!(
        contrast(back.foreground, back.background) >= 4.5,
        "text and background have to stay apart, got {:.2}:1",
        contrast(back.foreground, back.background)
    );
}
