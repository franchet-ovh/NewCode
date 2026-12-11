//! The colors a shell draws with, per scheme.
//!
//! Both schemes are set as explicit colors, including the dark one that started as the
//! emulator's own. Handing the emulator `None` to mean "back to your defaults" does not put
//! them back, so a shell that had been through the light scheme once stayed light — which
//! against a dark background is text the color of its own background.

use libghostty_vt::{
    Terminal,
    render::Colors,
    style::{Palette, PaletteIndex, RgbColor},
};

use crate::{ColorScheme, Error, Result};

/// The light scheme's own colors, dark enough to read on paper. `white` is a grey rather than
/// white for the same reason, and `bright white` is the darkest of all: programs reach for it
/// to emphasise, which on a light background means going darker.
const LIGHT_FOREGROUND: u32 = 0x1d1a16;
const LIGHT_BACKGROUND: u32 = 0xfffdf9;
const LIGHT_CURSOR: u32 = 0xb7522d;

const LIGHT_ANSI: &[(PaletteIndex, u32)] = &[
    (PaletteIndex::BLACK, 0x2f2b26),
    (PaletteIndex::RED, 0xa12d22),
    (PaletteIndex::GREEN, 0x247045),
    (PaletteIndex::YELLOW, 0x8a6100),
    (PaletteIndex::BLUE, 0x2b5fad),
    (PaletteIndex::MAGENTA, 0x96468f),
    (PaletteIndex::CYAN, 0x1f6b6b),
    (PaletteIndex::WHITE, 0x6a6156),
    (PaletteIndex::BRIGHT_BLACK, 0x6a6156),
    (PaletteIndex::BRIGHT_RED, 0xc2382b),
    (PaletteIndex::BRIGHT_GREEN, 0x27794a),
    (PaletteIndex::BRIGHT_YELLOW, 0x8f6905),
    (PaletteIndex::BRIGHT_BLUE, 0x3068bd),
    (PaletteIndex::BRIGHT_MAGENTA, 0xa5449d),
    (PaletteIndex::BRIGHT_CYAN, 0x257474),
    (PaletteIndex::BRIGHT_WHITE, 0x1d1a16),
];

/// Everything a terminal has to be told about color.
#[derive(Clone)]
pub(crate) struct Scheme {
    pub(crate) foreground: RgbColor,
    pub(crate) background: RgbColor,
    pub(crate) cursor: RgbColor,
    pub(crate) palette: Palette,
}

/// The scheme the emulator arrived with, read off the render state before anything has
/// changed it. This is what [`ColorScheme::Dark`] is — Ghostty's own colors — kept so they
/// can be put back exactly rather than asked for again.
pub(crate) fn emulator_scheme(colors: &Colors) -> Scheme {
    Scheme {
        foreground: colors.foreground,
        background: colors.background,
        cursor: colors.cursor.unwrap_or(colors.foreground),
        palette: Palette(colors.palette),
    }
}

/// Point the emulator at the scheme asked for.
pub(crate) fn apply(
    terminal: &mut Terminal<'_, '_>,
    emulator: &Scheme,
    scheme: ColorScheme,
) -> Result<()> {
    let colors = match scheme {
        ColorScheme::Dark => emulator.clone(),
        ColorScheme::Light => light_from(emulator),
        ColorScheme::Custom {
            foreground,
            background,
            cursor,
            light_palette,
        } => Scheme {
            foreground: to_rgb(foreground),
            background: to_rgb(background),
            cursor: to_rgb(cursor),
            palette: if light_palette {
                light_from(emulator).palette
            } else {
                emulator.palette
            },
        },
    };

    terminal
        .set_default_fg_color(Some(colors.foreground))
        .and_then(|terminal| terminal.set_default_bg_color(Some(colors.background)))
        .and_then(|terminal| terminal.set_default_cursor_color(Some(colors.cursor)))
        .and_then(|terminal| terminal.set_default_color_palette(Some(colors.palette)))
        .map_err(|error| Error::context("failed to set the terminal's colors", error))?;
    Ok(())
}

/// The light scheme, built by overriding the named colors of whatever the emulator started
/// with. The 240 entries beyond the named sixteen are a fixed color cube either way, so they
/// are left as they were.
fn light_from(emulator: &Scheme) -> Scheme {
    let mut palette = emulator.palette;
    for (index, color) in LIGHT_ANSI {
        palette.0[usize::from(index.0)] = rgb(*color);
    }

    Scheme {
        foreground: rgb(LIGHT_FOREGROUND),
        background: rgb(LIGHT_BACKGROUND),
        cursor: rgb(LIGHT_CURSOR),
        palette,
    }
}

fn to_rgb(color: egui::Color32) -> RgbColor {
    RgbColor {
        r: color.r(),
        g: color.g(),
        b: color.b(),
    }
}

const fn rgb(hex: u32) -> RgbColor {
    RgbColor {
        r: ((hex >> 16) & 0xff) as u8,
        g: ((hex >> 8) & 0xff) as u8,
        b: (hex & 0xff) as u8,
    }
}

#[cfg(test)]
mod tests;
