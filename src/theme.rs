//! Colour palettes for light and dark mode and the egui style built from them.

use crate::disk::Health;
use eframe::egui::{self, Color32, FontFamily, FontId, Rounding, Stroke, TextStyle};

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    // Main (right-hand) area.
    pub bg: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub track: Color32,
    pub input_bg: Color32,
    // Left menu (keeps its navy in dark mode).
    pub sidebar: Color32,
    pub side_card: Color32,
    pub side_hover: Color32,
    pub side_border: Color32,
    pub side_dim: Color32,
    pub side_track: Color32,
    // Accents and status.
    pub accent: Color32,
    pub accent2: Color32,
    pub accent_soft: Color32,
    pub pool_text: Color32,
    pub good: Color32,
    pub caution: Color32,
    pub bad: Color32,
    pub unknown: Color32,
}

impl Palette {
    /// Dark ("Midnight"): one deep blue-black family, the left menu a
    /// touch darker than the content, softer blue accent.
    pub fn dark() -> Self {
        let c = Color32::from_rgb;
        Palette {
            dark: true,
            bg: c(0x0E, 0x13, 0x1C),
            card: c(0x15, 0x1B, 0x26),
            card_hover: c(0x1A, 0x21, 0x30),
            border: c(0x23, 0x2C, 0x3B),
            text: c(0xE8, 0xEC, 0xF3),
            text_dim: c(0x93, 0x9D, 0xB0),
            track: c(0x23, 0x2C, 0x3B),
            input_bg: c(0x12, 0x18, 0x22),
            sidebar: c(0x0A, 0x0E, 0x15),
            side_card: c(0x11, 0x17, 0x23),
            side_hover: c(0x14, 0x1B, 0x28),
            side_border: c(0x1C, 0x24, 0x33),
            side_dim: c(0x8A, 0x94, 0xA8),
            side_track: c(0x1A, 0x21, 0x30),
            accent: c(0x5B, 0x8D, 0xEF),
            accent2: c(0x22, 0xD3, 0xEE),
            accent_soft: c(0x1A, 0x26, 0x3E),
            pool_text: c(0x93, 0xB4, 0xF5),
            good: c(0x34, 0xD3, 0x99),
            caution: c(0xFB, 0xBF, 0x24),
            bad: c(0xF8, 0x71, 0x71),
            unknown: c(0x94, 0xA3, 0xB8),
        }
    }

    pub fn light() -> Self {
        let c = Color32::from_rgb;
        Palette {
            dark: false,
            bg: c(0xF3, 0xF5, 0xFA),
            card: c(0xFF, 0xFF, 0xFF),
            card_hover: c(0xF0, 0xF4, 0xFF),
            border: c(0xE1, 0xE6, 0xEF),
            text: c(0x0F, 0x17, 0x2A),
            text_dim: c(0x5B, 0x67, 0x80),
            track: c(0xE7, 0xEB, 0xF3),
            input_bg: c(0xF6, 0xF8, 0xFC),
            sidebar: c(0xFF, 0xFF, 0xFF),
            side_card: c(0xFF, 0xFF, 0xFF),
            side_hover: c(0xF0, 0xF4, 0xFF),
            side_border: c(0xE1, 0xE6, 0xEF),
            side_dim: c(0x5B, 0x67, 0x80),
            side_track: c(0xE7, 0xEB, 0xF3),
            accent: c(0x25, 0x63, 0xEB),
            accent2: c(0x06, 0xB6, 0xD4),
            accent_soft: c(0xE3, 0xEC, 0xFF),
            pool_text: c(0x1D, 0x4E, 0xD8),
            good: c(0x05, 0x96, 0x69),
            caution: c(0xD9, 0x77, 0x06),
            bad: c(0xDC, 0x26, 0x26),
            unknown: c(0x64, 0x74, 0x8B),
        }
    }

    pub fn health(&self, h: Health) -> Color32 {
        match h {
            Health::Good => self.good,
            Health::Caution => self.caution,
            Health::Bad => self.bad,
            Health::Unknown => self.unknown,
        }
    }

    /// A translucent version of a colour for pill / badge backgrounds.
    pub fn soft(&self, c: Color32) -> Color32 {
        let a = if self.dark { 46 } else { 30 };
        Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
    }
}

pub const BOLD: &str = "bold";

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD.into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Apply the palette to egui's global style.
pub fn apply(ctx: &egui::Context, p: &Palette) {
    let mut v = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = p.bg;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_rounding = Rounding::same(14.0);
    v.menu_rounding = Rounding::same(10.0);
    v.extreme_bg_color = p.input_bg;
    v.faint_bg_color = p.card_hover;
    v.override_text_color = Some(p.text);
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = p.accent_soft;
    v.selection.stroke = Stroke::new(1.0, p.accent);

    let r = Rounding::same(8.0);
    v.widgets.noninteractive.bg_fill = p.card;
    v.widgets.noninteractive.weak_bg_fill = p.card;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.noninteractive.rounding = r;

    v.widgets.inactive.bg_fill = p.card;
    v.widgets.inactive.weak_bg_fill = p.card;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.inactive.rounding = r;

    v.widgets.hovered.bg_fill = p.card_hover;
    v.widgets.hovered.weak_bg_fill = p.card_hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.hovered.rounding = r;

    v.widgets.active.bg_fill = p.accent_soft;
    v.widgets.active.weak_bg_fill = p.accent_soft;
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.active.rounding = r;

    v.widgets.open = v.widgets.active.clone();

    let mut s = (*ctx.style()).clone();
    s.visuals = v;
    // App-style text: labels aren't selectable, so they never swallow clicks
    // or window drags.
    s.interaction.selectable_labels = false;
    {
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        s.text_styles.insert(TextStyle::Heading, bold(22.0));
        s.text_styles.insert(TextStyle::Body, regular(14.0));
        s.text_styles.insert(TextStyle::Button, regular(13.5));
        s.text_styles.insert(TextStyle::Small, regular(12.0));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace));
    }
    ctx.set_style(s);
}

/// Load Segoe UI (Windows) for a native look, keeping egui's bundled fonts
/// as fallbacks for symbols.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let candidates_regular = [
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    let candidates_bold = [
        "C:\\Windows\\Fonts\\seguisb.ttf",
        "C:\\Windows\\Fonts\\segoeuib.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ];
    let candidates_mono = [
        "C:\\Windows\\Fonts\\consola.ttf",
        "C:\\Windows\\Fonts\\CascadiaMono.ttf",
    ];
    let candidates_symbol = ["C:\\Windows\\Fonts\\seguisym.ttf"];

    let load = |paths: &[&str]| paths.iter().find_map(|p| std::fs::read(p).ok());

    let mut prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut bold_family = prop.clone();

    if let Some(bytes) = load(&candidates_regular[..]) {
        fonts.font_data.insert("ui".into(), egui::FontData::from_owned(bytes));
        prop.insert(0, "ui".into());
    }
    if let Some(bytes) = load(&candidates_bold[..]) {
        fonts
            .font_data
            .insert("ui-bold".into(), egui::FontData::from_owned(bytes));
        bold_family.insert(0, "ui-bold".into());
    } else {
        bold_family = prop.clone();
    }
    if let Some(bytes) = load(&candidates_symbol[..]) {
        fonts.font_data.insert("sym".into(), egui::FontData::from_owned(bytes));
        prop.push("sym".into());
        bold_family.push("sym".into());
    }
    if let Some(bytes) = load(&candidates_mono[..]) {
        fonts.font_data.insert("mono".into(), egui::FontData::from_owned(bytes));
        if let Some(m) = fonts.families.get_mut(&FontFamily::Monospace) {
            m.insert(0, "mono".into());
        }
    }
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(FontFamily::Name(BOLD.into()), bold_family);
    ctx.set_fonts(fonts);
}
