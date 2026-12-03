//! Bytesprawl's palette as Rune colours, and the rune-kit theme built from it.

use bytesprawl::theme as t;
use bytesprawl::theme::Color32;
use rune::{Color, TextStyle};
use rune_kit::{Kit, PaletteSeed};

/// An sRGB byte colour (the egui app's palette) as Rune's linear colour.
pub fn rgb(c: Color32) -> Color {
    let d = |v: u8| rune::color::srgb_decode(v as f32 / 255.0);
    Color {
        r: d(c.r()),
        g: d(c.g()),
        b: d(c.b()),
        a: 1.0,
    }
}

pub fn bg() -> Color {
    rgb(t::BG)
}
pub fn panel() -> Color {
    rgb(t::PANEL)
}
pub fn raised() -> Color {
    rgb(t::RAISED)
}
pub fn border() -> Color {
    rgb(t::BORDER)
}
pub fn text() -> Color {
    rgb(t::TEXT)
}
pub fn muted() -> Color {
    rgb(t::MUTED)
}
pub fn accent() -> Color {
    rgb(t::ACCENT)
}
pub fn danger() -> Color {
    rgb(t::DANGER)
}
pub fn warn() -> Color {
    rgb(t::WARN)
}
pub fn success() -> Color {
    rgb(t::SUCCESS)
}

/// One type scale, as the egui app's (12/14/16/20/28).
pub const SMALL: TextStyle = TextStyle::new(12.0, 400.0);
pub const BODY: TextStyle = TextStyle::new(14.0, 400.0);
pub const STRONG: TextStyle = TextStyle::new(14.0, 600.0);
pub const LARGE: TextStyle = TextStyle::new(16.0, 500.0);
pub const HEADING: TextStyle = TextStyle::new(20.0, 600.0);
pub const DISPLAY: TextStyle = TextStyle::new(28.0, 500.0);
pub const HERO: TextStyle = TextStyle::new(40.0, 500.0);

pub fn kit() -> Kit {
    let mut k = Kit::from_palette(PaletteSeed {
        bg: bg(),
        fg: text(),
        accent: accent(),
    });
    k.radius.sm = 6.0;
    k.radius.md = 6.0;
    // Bytesprawl's primary buttons are accent blue with white ink, not the kit's contrast colour.
    k.c.bg_icon_button_contrast = accent();
    k.c.submit_fg = Color::WHITE;
    k.c.submit_icon = Color::WHITE;
    k.c.submit_hover = Color::WHITE.alpha(0.12);
    k.c.submit_highlight = Color::WHITE.alpha(0.0);
    k
}

/// Disk fullness colour: blue, then amber past 75 %, red past 90 %.
pub fn usage(frac: f32) -> Color {
    if frac > 0.9 {
        danger()
    } else if frac > 0.75 {
        warn()
    } else {
        accent()
    }
}

/// A horizontal bar, `frac` of the way filled.
pub fn bar(key: &str, frac: f32, h: f32, color: Color) -> rune::El {
    use rune::el;
    el().key(key.to_string())
        .w_full()
        .h(h)
        .radius(h / 2.0)
        .fill(bg())
        .child(
            el().key("fill")
                .w_frac(frac.clamp(0.0, 1.0))
                .h(h)
                .radius(h / 2.0)
                .fill(color),
        )
}
