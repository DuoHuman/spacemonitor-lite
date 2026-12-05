// Synced from the SpaceMonitor app's design kit; local changes may be overwritten by the next sync.
//! Design tokens (colors, type, geometry), fonts and icons. Every color in the UI comes from
//! here; components never spell out a hex value. Two palettes, dark "Graphite" and light
//! "Paper"; [`pal`] is the single switch point ([`set_light`]).
//!
//! Fonts: Inter (UI) and JetBrains Mono (paths, ids, technical values), both SIL OFL 1.1.
//! Icons: Lucide as a font (ISC). All three are subset to the glyphs we use; licenses and
//! the subset command are in `assets/fonts/README.md`.

use std::sync::Arc;

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, RichText, Stroke};

/// A full set of color tokens. Some (tooltip, disabled, table header) are defined for the
/// screens of the next stages and the light palette; they are part of the token set.
#[allow(dead_code)]
pub struct Palette {
    pub background: Color32,
    pub sidebar: Color32,
    pub surface: Color32,
    pub surface_elevated: Color32,
    pub border: Color32,
    pub primary: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub growth: Color32,
    pub critical: Color32,
    // Interaction states.
    pub hover: Color32,
    pub pressed: Color32,
    pub selected: Color32,
    pub selected_text: Color32,
    pub focus: Color32,
    pub disabled: Color32,
    pub tooltip: Color32,
    pub popup: Color32,
    pub scrollbar: Color32,
    // Tables.
    pub table_header: Color32,
    pub table_row_alt: Color32,
    // Charts.
    pub chart_bg: Color32,
    pub chart_grid: Color32,
    pub series_total: Color32,
    pub series_growth: Color32,
    pub series_shrink: Color32,
    /// Track behind bars and progress.
    pub track: Color32,
    // Monitoring states.
    pub state_live: Color32,
    pub state_busy: Color32,
    pub state_stopped: Color32,
    pub state_failed: Color32,
}

/// Graphite dark theme (tokens from the SpaceMonitor 2.0 design brief).
pub const DARK: Palette = Palette {
    background: Color32::from_rgb(0x11, 0x15, 0x1C),
    sidebar: Color32::from_rgb(0x15, 0x1A, 0x23),
    surface: Color32::from_rgb(0x1B, 0x22, 0x2D),
    surface_elevated: Color32::from_rgb(0x23, 0x2C, 0x38),
    border: Color32::from_rgb(0x30, 0x3A, 0x49),
    primary: Color32::from_rgb(0x7B, 0x9F, 0xEF),
    text: Color32::from_rgb(0xE9, 0xED, 0xF5),
    text_secondary: Color32::from_rgb(0x9B, 0xA8, 0xBA),
    text_muted: Color32::from_rgb(0x77, 0x83, 0x98),
    success: Color32::from_rgb(0x5B, 0xC5, 0xA7),
    warning: Color32::from_rgb(0xE7, 0xB7, 0x6B),
    growth: Color32::from_rgb(0xF2, 0x9B, 0x76),
    critical: Color32::from_rgb(0xED, 0x71, 0x6F),
    hover: Color32::from_rgb(0x2A, 0x34, 0x42),
    pressed: Color32::from_rgb(0x31, 0x3C, 0x4C),
    selected: Color32::from_rgb(0x24, 0x36, 0x58),
    selected_text: Color32::from_rgb(0xDC, 0xE6, 0xFC),
    focus: Color32::from_rgb(0x7B, 0x9F, 0xEF),
    disabled: Color32::from_rgb(0x55, 0x5F, 0x70),
    tooltip: Color32::from_rgb(0x26, 0x30, 0x3D),
    popup: Color32::from_rgb(0x1F, 0x27, 0x33),
    scrollbar: Color32::from_rgb(0x3A, 0x45, 0x55),
    table_header: Color32::from_rgb(0x1F, 0x27, 0x33),
    table_row_alt: Color32::from_rgb(0x1E, 0x25, 0x31),
    chart_bg: Color32::from_rgb(0x18, 0x1E, 0x28),
    chart_grid: Color32::from_rgb(0x29, 0x32, 0x40),
    series_total: Color32::from_rgb(0x7B, 0x9F, 0xEF),
    series_growth: Color32::from_rgb(0xF2, 0x9B, 0x76),
    series_shrink: Color32::from_rgb(0x5B, 0xC5, 0xA7),
    track: Color32::from_rgb(0x2A, 0x33, 0x41),
    state_live: Color32::from_rgb(0x5B, 0xC5, 0xA7),
    state_busy: Color32::from_rgb(0x7B, 0x9F, 0xEF),
    state_stopped: Color32::from_rgb(0x77, 0x83, 0x98),
    state_failed: Color32::from_rgb(0xED, 0x71, 0x6F),
};

/// Light "Paper" theme: the same roles, contrast for a white surface (text ≥ 4.5:1).
pub const LIGHT: Palette = Palette {
    background: Color32::from_rgb(0xF3, 0xF5, 0xF8),
    sidebar: Color32::from_rgb(0xE9, 0xED, 0xF2),
    surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    surface_elevated: Color32::from_rgb(0xF6, 0xF8, 0xFB),
    border: Color32::from_rgb(0xD4, 0xDA, 0xE3),
    primary: Color32::from_rgb(0x2F, 0x63, 0xD0),
    text: Color32::from_rgb(0x16, 0x1D, 0x28),
    text_secondary: Color32::from_rgb(0x45, 0x51, 0x63),
    text_muted: Color32::from_rgb(0x66, 0x71, 0x82),
    success: Color32::from_rgb(0x15, 0x80, 0x60),
    warning: Color32::from_rgb(0x9A, 0x60, 0x08),
    growth: Color32::from_rgb(0xB8, 0x4A, 0x1F),
    critical: Color32::from_rgb(0xC0, 0x33, 0x31),
    hover: Color32::from_rgb(0xE6, 0xEB, 0xF2),
    pressed: Color32::from_rgb(0xDA, 0xE1, 0xEB),
    selected: Color32::from_rgb(0xDB, 0xE6, 0xFA),
    selected_text: Color32::from_rgb(0x1A, 0x3C, 0x8A),
    focus: Color32::from_rgb(0x2F, 0x63, 0xD0),
    disabled: Color32::from_rgb(0xA5, 0xAE, 0xBB),
    tooltip: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    popup: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    scrollbar: Color32::from_rgb(0xBF, 0xC7, 0xD3),
    table_header: Color32::from_rgb(0xF0, 0xF3, 0xF7),
    table_row_alt: Color32::from_rgb(0xF8, 0xFA, 0xFC),
    chart_bg: Color32::from_rgb(0xFA, 0xFB, 0xFD),
    chart_grid: Color32::from_rgb(0xE2, 0xE7, 0xEE),
    series_total: Color32::from_rgb(0x2F, 0x63, 0xD0),
    series_growth: Color32::from_rgb(0xB8, 0x4A, 0x1F),
    series_shrink: Color32::from_rgb(0x15, 0x80, 0x60),
    track: Color32::from_rgb(0xE3, 0xE8, 0xEF),
    state_live: Color32::from_rgb(0x15, 0x80, 0x60),
    state_busy: Color32::from_rgb(0x2F, 0x63, 0xD0),
    state_stopped: Color32::from_rgb(0x66, 0x71, 0x82),
    state_failed: Color32::from_rgb(0xC0, 0x33, 0x31),
};

static LIGHT_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The active palette.
pub fn pal() -> &'static Palette {
    if is_light() {
        &LIGHT
    } else {
        &DARK
    }
}

pub fn is_light() -> bool {
    LIGHT_ON.load(std::sync::atomic::Ordering::Relaxed)
}

/// Switches the palette and rebuilds the egui style from it.
pub fn set_light(ctx: &egui::Context, light: bool) {
    LIGHT_ON.store(light, std::sync::atomic::Ordering::Relaxed);
    ctx.set_theme(if light { egui::Theme::Light } else { egui::Theme::Dark });
    ctx.all_styles_mut(apply_style);
    ctx.request_repaint();
}

/// Category colours are made for the dark surface; on the light one they are darkened so
/// that a dot, a bar or a label stays readable.
fn ink(c: Color32) -> Color32 {
    if !is_light() {
        return c;
    }
    let d = |x: u8| (x as f32 * 0.72).round() as u8;
    Color32::from_rgb(d(c.r()), d(c.g()), d(c.b()))
}

/// Neutral color for an unknown agent or "other".
pub const OTHER: Color32 = Color32::from_rgb(0x6B, 0x76, 0x88);

/// `c` blended toward the background: tinted fills behind colored content.
pub fn tint(c: Color32, amount: f32) -> Color32 {
    let b = pal().surface;
    let mix = |x: u8, y: u8| (y as f32 + (x as f32 - y as f32) * amount).round() as u8;
    Color32::from_rgb(mix(c.r(), b.r()), mix(c.g(), b.g()), mix(c.b(), b.b()))
}

// ---- Geometry ----

pub const RADIUS: u8 = 8;
pub const RADIUS_SMALL: u8 = 5;
pub const PAGE_MARGIN: i8 = 22;
pub const GAP: f32 = 14.0;
pub const NAV_WIDTH: f32 = 208.0;
pub const NAV_COLLAPSED: f32 = 54.0;

// ---- Type ----

pub const SIZE_METRIC: f32 = 28.0;
pub const SIZE_PAGE_TITLE: f32 = 24.0;
pub const SIZE_SECTION: f32 = 15.5;
pub const SIZE_BODY: f32 = 13.5;
pub const SIZE_SMALL: f32 = 11.5;
pub const SIZE_MONO: f32 = 12.0;
pub const SIZE_ICON: f32 = 17.0;

const SEMIBOLD: &str = "semibold";
const ICONS: &str = "icons";

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// Lucide icon codepoints (subset in `assets/fonts/lucide.ttf`). The catalog lists every
/// glyph in the subset, used or not yet.
#[allow(dead_code)]
pub mod icon {
    pub const OVERVIEW: &str = "\u{e104}"; // layout-grid
    pub const ACTIVITY: &str = "\u{e038}";
    pub const STORAGE: &str = "\u{e0b1}"; // database
    pub const ARTIFACTS: &str = "\u{e52d}"; // layers
    pub const AGENTS: &str = "\u{e1ba}"; // bot
    pub const HISTORY: &str = "\u{e1f4}";
    pub const SETTINGS: &str = "\u{e157}";
    pub const SEARCH: &str = "\u{e154}";
    pub const DUPES: &str = "\u{e0a2}"; // copy
    pub const DISK: &str = "\u{e0f0}"; // hard-drive
    pub const MCP: &str = "\u{e382}"; // plug
    pub const FOLDER: &str = "\u{e0dc}";
    pub const FOLDER_OPEN: &str = "\u{e246}";
    pub const FOLDER_SEARCH: &str = "\u{e33c}";
    pub const FILE: &str = "\u{e0c4}";
    pub const CHEVRON_DOWN: &str = "\u{e071}";
    pub const CHEVRON_RIGHT: &str = "\u{e073}";
    pub const REFRESH: &str = "\u{e148}";
    pub const MORE: &str = "\u{e0ba}"; // ellipsis
    pub const TRENDING_UP: &str = "\u{e190}";
    pub const ARROW_RIGHT: &str = "\u{e04d}";
    pub const WARNING: &str = "\u{e192}"; // triangle-alert
    pub const ALERT: &str = "\u{e07b}"; // circle-alert
    pub const INFO: &str = "\u{e0fe}";
    pub const STOP: &str = "\u{e16a}"; // square
    pub const PLAY: &str = "\u{e13f}";
    pub const CLOSE: &str = "\u{e1b1}";
    pub const NAV_COLLAPSE: &str = "\u{e21b}"; // panel-left-close
    pub const NAV_EXPAND: &str = "\u{e21c}"; // panel-left-open
    pub const LANGUAGE: &str = "\u{e103}";
    pub const CLOCK: &str = "\u{e08b}";
    pub const SHIELD_ALERT: &str = "\u{e1fd}";
    pub const SHIELD_CHECK: &str = "\u{e1fe}";
    pub const LOG: &str = "\u{e463}"; // scroll-text
    pub const LOGO: &str = "\u{e065}"; // box
    pub const CHECK: &str = "\u{e225}"; // circle-check
    pub const ZAP: &str = "\u{e1b3}";
    pub const MONITOR: &str = "\u{e120}";
}

/// An icon glyph as text.
pub fn icon_text(glyph: &str, size: f32, color: Color32) -> RichText {
    RichText::new(glyph).font(FontId::new(size, FontFamily::Name(ICONS.into()))).color(color)
}

/// Installs fonts and the egui style built from the tokens.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let add = |f: &mut FontDefinitions, name: &str, data: &'static [u8]| {
        f.font_data.insert(name.to_owned(), Arc::new(FontData::from_static(data)));
    };
    add(&mut fonts, "inter", include_bytes!("../assets/fonts/Inter-Regular.ttf"));
    add(&mut fonts, "inter-semibold", include_bytes!("../assets/fonts/Inter-SemiBold.ttf"));
    add(&mut fonts, "jetbrains-mono", include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"));
    add(&mut fonts, "lucide", include_bytes!("../assets/fonts/lucide.ttf"));
    let defaults_prop = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let defaults_mono = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    // Inter first; egui's bundled fonts stay as fallback for rare glyphs; icons last so an
    // icon codepoint can sit inside any label.
    let chain = |first: &[&str], rest: &[String]| -> Vec<String> {
        let mut v: Vec<String> = first.iter().map(|s| s.to_string()).collect();
        v.extend(rest.iter().cloned());
        v.push("lucide".into());
        v
    };
    fonts.families.insert(FontFamily::Proportional, chain(&["inter"], &defaults_prop));
    fonts.families.insert(FontFamily::Monospace, chain(&["jetbrains-mono"], &defaults_mono));
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), chain(&["inter-semibold", "inter"], &defaults_prop));
    fonts.families.insert(FontFamily::Name(ICONS.into()), vec!["lucide".into(), "inter".into()]);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(apply_style);
}

fn apply_style(s: &mut egui::Style) {
    // Labels are not text to select: rows are objects (hover, click, drag), and a drag over
    // a card must not paint a text selection across it.
    s.interaction.selectable_labels = false;
    use egui::TextStyle;
    let p = pal();
    s.text_styles = [
        (TextStyle::Small, regular(SIZE_SMALL)),
        (TextStyle::Body, regular(SIZE_BODY)),
        (TextStyle::Button, regular(SIZE_BODY)),
        (TextStyle::Heading, semibold(SIZE_PAGE_TITLE)),
        (TextStyle::Monospace, mono(SIZE_MONO)),
    ]
    .into();
    s.spacing.item_spacing = egui::vec2(8.0, 6.0);
    s.spacing.button_padding = egui::vec2(10.0, 5.0);
    s.spacing.interact_size.y = 24.0;
    s.spacing.menu_margin = Margin::same(6);
    s.spacing.window_margin = Margin::same(16);
    s.spacing.scroll.bar_width = 8.0;
    s.spacing.scroll.floating = true;

    let light = is_light();
    let v = &mut s.visuals;
    *v = if light { egui::Visuals::light() } else { egui::Visuals::dark() };
    v.dark_mode = !light;
    v.panel_fill = p.background;
    v.window_fill = p.popup;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(RADIUS + 2);
    v.menu_corner_radius = CornerRadius::same(RADIUS);
    let (ws, ps) = if light { (45, 35) } else { (110, 90) };
    v.window_shadow = egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(ws) };
    v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(ps) };
    v.extreme_bg_color = p.chart_bg;
    v.text_edit_bg_color = Some(p.sidebar);
    v.faint_bg_color = p.table_row_alt;
    v.code_bg_color = p.surface_elevated;
    v.hyperlink_color = p.primary;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.critical;
    v.selection.bg_fill = p.selected;
    v.selection.stroke = Stroke::new(1.0, p.selected_text);
    v.weak_text_color = Some(p.text_muted);
    v.override_text_color = None;
    v.striped = false;

    let r = CornerRadius::same(RADIUS_SMALL + 1);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text_secondary);
    w.noninteractive.corner_radius = r;
    w.inactive.bg_fill = p.surface_elevated;
    w.inactive.weak_bg_fill = p.surface_elevated;
    w.inactive.bg_stroke = Stroke::new(1.0, p.border);
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = r;
    w.hovered.bg_fill = p.hover;
    w.hovered.weak_bg_fill = p.hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.scrollbar);
    w.hovered.fg_stroke = Stroke::new(1.5, p.text);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.bg_fill = p.pressed;
    w.active.weak_bg_fill = p.pressed;
    w.active.bg_stroke = Stroke::new(1.0, p.focus);
    w.active.fg_stroke = Stroke::new(1.5, p.text);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.bg_fill = p.pressed;
    w.open.weak_bg_fill = p.pressed;
    w.open.bg_stroke = Stroke::new(1.0, p.border);
    w.open.fg_stroke = Stroke::new(1.0, p.text);
    w.open.corner_radius = r;
}

#[cfg(test)]
mod tests {
    #[test]
    fn fonts_are_embedded() {
        for f in [
            &include_bytes!("../assets/fonts/Inter-Regular.ttf")[..],
            &include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")[..],
            &include_bytes!("../assets/fonts/lucide.ttf")[..],
        ] {
            assert!(f.len() > 10_000);
        }
    }
}
