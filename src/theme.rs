//! The colours of Kine's window. A theme is three colours and an accent, all the others are mixed from those.

use std::cell::Cell;

use eframe::egui::Color32;

use crate::settings::Settings;

pub type Rgb = [u8; 3];

pub struct Theme {
    pub name: &'static str,
    pub back: Rgb,
    pub card: Rgb,
    pub text: Rgb,
    pub accent: Rgb,
}

const fn theme(name: &'static str, back: u32, card: u32, text: u32, accent: u32) -> Theme {
    const fn rgb(c: u32) -> Rgb {
        [(c >> 16) as u8, (c >> 8) as u8, c as u8]
    }
    Theme { name, back: rgb(back), card: rgb(card), text: rgb(text), accent: rgb(accent) }
}

pub const THEMES: [Theme; 3] = [
    theme("Dark", 0x0c0c0e, 0x19191b, 0xe8e9ed, 0xd63440),
    theme("Light", 0xeeeef2, 0xffffff, 0x1c1c22, 0xd63440),
    theme("Black", 0x000000, 0x0d0d0f, 0xf2f2f5, 0xd63440),
];
/// The name of the theme you mix yourself.
pub const OWN: &str = "My own";

#[derive(Clone, Copy, PartialEq)]
pub struct Colours {
    pub back: Color32,
    pub card: Color32,
    pub edge: Color32,
    pub field: Color32,
    pub field_lit: Color32,
    pub rail: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub accent: Color32,
    pub accent_lit: Color32,
    /// Behind the tab that is open.
    pub accent_dark: Color32,
    /// Accent coloured words and drawings on a card.
    pub accent_ink: Color32,
    /// Words on the accent colour.
    pub on_accent: Color32,
}

fn mix(a: Rgb, b: Rgb, part: f32) -> Rgb {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * part).round() as u8)
}

fn bright([r, g, b]: Rgb) -> f32 {
    (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) / 255.0
}

/// The theme in use, or the first one if it is not known (any more).
fn picked(s: &Settings) -> &'static Theme {
    THEMES.iter().find(|t| t.name == s.theme).unwrap_or(&THEMES[0])
}

/// The accent colour the theme has by itself.
pub fn own_accent(s: &Settings) -> Rgb {
    picked(s).accent
}

/// Goes to another theme. The accent colour you picked stays.
pub fn switch(s: &mut Settings, name: &str) {
    // Your own one starts as the theme you had, until you mix something yourself.
    if name == OWN && THEMES.iter().any(|t| s.own_theme == [t.back, t.card, t.text]) {
        let t = picked(s);
        s.own_theme = [t.back, t.card, t.text];
    }
    s.theme = name.into();
}

impl Colours {
    pub fn new(s: &Settings) -> Self {
        let t = picked(s);
        let [back, card, text] = if s.theme == OWN { s.own_theme } else { [t.back, t.card, t.text] };
        let accent = s.accent.unwrap_or(t.accent);
        let c = |[r, g, b]: Rgb| Color32::from_rgb(r, g, b);
        let on_card = |part| c(mix(card, text, part));
        // On a dark card a bit lighter than the accent, on a light one a bit darker, or it is hard to read.
        let ink = if bright(card) < 0.5 { mix(accent, [255; 3], 0.12) } else { mix(accent, [0; 3], 0.12) };
        Self {
            back: c(back),
            card: c(card),
            edge: on_card(0.12),
            field: on_card(0.05),
            field_lit: on_card(0.11),
            rail: on_card(0.2),
            text: c(text),
            dim: on_card(0.62),
            accent: c(accent),
            accent_lit: c(mix(accent, [255; 3], 0.1)),
            accent_dark: c(mix(card, accent, 0.28)),
            accent_ink: c(ink),
            on_accent: if bright(accent) < 0.65 { Color32::WHITE } else { Color32::from_rgb(20, 20, 24) },
        }
    }
}

thread_local! {
    static NOW: Cell<Colours> = Cell::new(Colours::new(&Settings::default()));
}

/// The colours to draw with. Only the window's own thread draws.
pub fn now() -> Colours {
    NOW.get()
}

pub fn set(colours: Colours) {
    NOW.set(colours);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_accent_stays() {
        let mut s = Settings { accent: Some([1, 160, 255]), ..Default::default() };
        for name in ["Light", "Black", OWN, "Dark"] {
            switch(&mut s, name);
            assert_eq!((s.theme.as_str(), s.accent), (name, Some([1, 160, 255])));
        }
    }

    #[test]
    fn your_own_colours_stay() {
        let mut s = Settings::default();
        switch(&mut s, "Light");
        switch(&mut s, OWN);
        assert_eq!(s.own_theme, [THEMES[1].back, THEMES[1].card, THEMES[1].text]);
        s.own_theme[0] = [10, 40, 60];
        let mixed = s.own_theme;
        for name in ["Dark", OWN, "Black", OWN] {
            switch(&mut s, name);
        }
        assert_eq!(s.own_theme, mixed);
    }

    /// Words have to stand out from what is behind them, in every theme.
    #[test]
    fn everything_can_be_read() {
        let light = |c: Color32| {
            let part = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * part(c.r()) + 0.7152 * part(c.g()) + 0.0722 * part(c.b())
        };
        let contrast = |a, b| {
            let (a, b) = (light(a) + 0.05, light(b) + 0.05);
            if a > b { a / b } else { b / a }
        };
        for t in &THEMES {
            let c = Colours::new(&Settings { theme: t.name.into(), ..Default::default() });
            for (what, a, b, least) in [
                ("text", c.text, c.card, 7.0),
                ("text on back", c.text, c.back, 7.0),
                ("text in a field", c.text, c.field_lit, 7.0),
                ("dim", c.dim, c.card, 4.0),
                ("button", c.on_accent, c.accent, 3.0),
                ("accent", c.accent_ink, c.card, 3.0),
            ] {
                assert!(contrast(a, b) >= least, "{what} in {}: {:.1}", t.name, contrast(a, b));
            }
        }
    }
}
