// Synced from the SpaceMonitor app's design kit; local changes may be overwritten by the next sync.
//! Reusable UI components drawn from the design tokens in [`crate::theme`]. Screens compose
//! these; none of them hard-codes a color or a size of its own.

use std::sync::Arc;

use eframe::egui::{
    self, text::LayoutJob, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Layout, Margin, Pos2, Rect, Response,
    Sense, Stroke, StrokeKind, TextFormat, Ui, UiBuilder, Vec2,
};
use sm_host_core::i18n::Lang;

use crate::theme::{self, icon, pal, semibold, tint, GAP, RADIUS, RADIUS_SMALL};

// ---- Text helpers ----

/// One line of text, cut with "…" to `max_w`.
pub fn fit(ui: &Ui, text: impl Into<String>, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(text.into(), TextFormat::simple(font, color));
    job.wrap.max_width = max_w.max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    ui.painter().layout_job(job)
}

/// Icon followed by text, vertically centered, for buttons and menu entries.
pub fn icon_job(glyph: &str, text: &str, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut f = TextFormat::simple(FontId::new(15.0, egui::FontFamily::Name("icons".into())), color);
    f.valign = Align::Center;
    job.append(glyph, 0.0, f);
    let mut t = TextFormat::simple(theme::regular(theme::SIZE_BODY), color);
    t.valign = Align::Center;
    job.append(text, 7.0, t);
    job
}

/// Button with an icon.
pub fn icon_button(ui: &mut Ui, glyph: &str, text: &str) -> Response {
    ui.add(egui::Button::new(icon_job(glyph, text, pal().text)).min_size(Vec2::new(0.0, 30.0)))
}

/// Primary (filled) button with an icon.
pub fn primary_button(ui: &mut Ui, glyph: &str, text: &str) -> Response {
    let p = pal();
    ui.add(
        egui::Button::new(icon_job(glyph, text, p.background))
            .fill(p.primary)
            .stroke(Stroke::NONE)
            .min_size(Vec2::new(0.0, 30.0)),
    )
}

/// Square icon-only button with a tooltip.
pub fn icon_only(ui: &mut Ui, glyph: &str, tooltip: &str) -> Response {
    let b = egui::Button::new(theme::icon_text(glyph, 16.0, pal().text_secondary)).min_size(Vec2::splat(30.0)).frame(true);
    ui.add(b).on_hover_text(tooltip)
}

/// A small glyph button without a frame (lights up on hover).
pub fn icon_plain(ui: &mut Ui, glyph: &str, tooltip: &str) -> Response {
    let b = egui::Button::new(theme::icon_text(glyph, 13.0, pal().text_muted)).min_size(Vec2::splat(22.0)).frame(false);
    ui.add(b).on_hover_text(tooltip).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The menu ("hamburger") button: three lines drawn on an `icon_only`-sized button (the icon
/// font subset has no menu glyph).
pub fn menu_button(ui: &mut Ui, tooltip: &str) -> Response {
    let resp = ui.add(egui::Button::new("").min_size(Vec2::splat(30.0)).frame(true)).on_hover_text(tooltip);
    let c = resp.rect.center();
    let stroke = egui::Stroke::new(1.6, pal().text_secondary);
    for dy in [-4.5, 0.0, 4.5] {
        ui.painter().line_segment([Pos2::new(c.x - 6.5, c.y + dy), Pos2::new(c.x + 6.5, c.y + dy)], stroke);
    }
    resp
}

/// «Stop monitoring» in a narrow top bar: a power symbol drawn on an `icon_only`-sized
/// button (a bare square read as «stop playback» and was not recognised).
pub fn stop_button(ui: &mut Ui, tooltip: &str) -> Response {
    let resp = ui.add(egui::Button::new("").min_size(Vec2::splat(30.0)).frame(true)).on_hover_text(tooltip);
    let c = resp.rect.center();
    let color = if resp.hovered() { pal().critical } else { pal().text_secondary };
    let stroke = egui::Stroke::new(1.7, color);
    // An open ring with a bar through the gap: the power / off sign.
    let r = 6.5;
    let pts: Vec<Pos2> = (0..=28)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + 0.6 + i as f32 / 28.0 * (2.0 * std::f32::consts::PI - 1.2);
            Pos2::new(c.x + r * a.cos(), c.y + 1.0 + r * a.sin())
        })
        .collect();
    ui.painter().add(egui::Shape::line(pts, stroke));
    ui.painter().line_segment([Pos2::new(c.x, c.y - 7.0), Pos2::new(c.x, c.y)], stroke);
    resp
}

// ---- Layout ----

/// Lays out panels of equal `height` in a row, widths by `weights`. When the row is narrower
/// than `min_width` per item, items wrap to further rows (wide windows: one row of 4 cards;
/// narrow: 2 × 2).
pub fn grid_row(ui: &mut Ui, height: f32, weights: &[f32], min_width: f32, mut item: impl FnMut(usize, &mut Ui)) {
    let avail = ui.available_width();
    let n = weights.len().max(1);
    let fit = (((avail + GAP) / (min_width + GAP)).floor() as usize).clamp(1, n);
    // Balanced rows: 4 items in a 3-wide space become 2 + 2, not 3 + 1.
    let per_row = n.div_ceil(n.div_ceil(fit));
    for (chunk_i, chunk) in weights.chunks(per_row).enumerate() {
        let total: f32 = chunk.iter().sum::<f32>().max(0.001);
        let usable = avail - GAP * (chunk.len() as f32 - 1.0);
        let (row, _) = ui.allocate_exact_size(Vec2::new(avail, height), Sense::hover());
        let mut x = row.left();
        for (k, w) in chunk.iter().enumerate() {
            let width = usable * w / total;
            let r = Rect::from_min_size(Pos2::new(x, row.top()), Vec2::new(width, height));
            let mut child = ui.new_child(UiBuilder::new().max_rect(r).layout(Layout::top_down(Align::Min)));
            child.set_clip_rect(r.intersect(ui.clip_rect()));
            item(chunk_i * per_row + k, &mut child);
            x += width + GAP;
        }
        ui.add_space(GAP - ui.spacing().item_spacing.y);
    }
}

/// A surface panel filling the current `ui` rectangle; `add` draws inside the padding.
pub fn surface<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let r = ui.max_rect();
    let p = pal();
    ui.painter().rect(r, CornerRadius::same(RADIUS), p.surface, Stroke::new(1.0, p.border), StrokeKind::Inside);
    let inner = r.shrink(16.0);
    let mut child = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Min)));
    child.set_clip_rect(inner.expand(2.0).intersect(ui.clip_rect()));
    add(&mut child)
}

/// A surface panel that grows with its content (for lists of unknown length).
/// A dialog over a dimmed window: wide margins and room between its parts (egui's popup
/// frame has 6 px margins, too tight for text and buttons).
pub fn modal<R>(ctx: &egui::Context, id: &str, backdrop: u8, add: impl FnOnce(&mut Ui) -> R) -> egui::ModalResponse<R> {
    let p = pal();
    let frame = egui::Frame::new()
        .fill(p.popup)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(egui::CornerRadius::same(RADIUS + 4))
        .inner_margin(egui::Margin::same(24))
        .shadow(ctx.global_style().visuals.window_shadow);
    egui::Modal::new(egui::Id::new(id)).backdrop_color(egui::Color32::from_black_alpha(backdrop)).frame(frame).show(ctx, |ui| {
        ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
        ui.spacing_mut().button_padding = egui::vec2(14.0, 7.0);
        add(ui)
    })
}

pub fn surface_auto<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Inside a vertical scroll area: at most `max` wide and never past the visible right edge.
/// The scroll content keeps the width of its widest frame (the first frame of a new window is
/// tiny), so its available width can run past the window and the page is cut on the right.
pub fn fit_width(ui: &mut Ui, max: f32) {
    // The clip includes the page margins; keep the same margin on the right as on the left.
    let margin = (ui.max_rect().left() - ui.clip_rect().left()).max(0.0);
    let visible = ui.clip_rect().right() - margin - ui.max_rect().left();
    ui.set_max_width(visible.min(max).max(1.0));
}

/// Page title, subtitle, and controls on the right.
pub fn page_header(ui: &mut Ui, glyph: &str, title: &str, subtitle: &str, right: impl FnOnce(&mut Ui)) {
    let p = pal();
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.label(theme::icon_text(glyph, 22.0, p.text_secondary));
                ui.label(egui::RichText::new(title).font(semibold(theme::SIZE_PAGE_TITLE)).color(p.text));
            });
            if !subtitle.is_empty() {
                ui.label(egui::RichText::new(subtitle).color(p.text_secondary));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
    ui.add_space(10.0);
}

/// Section title with an icon and controls on the right.
pub fn section_header(ui: &mut Ui, glyph: &str, title: &str, right: impl FnOnce(&mut Ui)) {
    let p = pal();
    ui.horizontal(|ui| {
        ui.set_min_height(26.0);
        if !glyph.is_empty() {
            ui.label(theme::icon_text(glyph, 16.0, p.text_secondary));
        }
        // The controls first, the title takes what is left (cut with an ellipsis).
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            right(ui);
            ui.add_space(8.0);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(egui::RichText::new(title).font(semibold(theme::SIZE_SECTION)).color(p.text)).truncate());
            });
        });
    });
    ui.add_space(6.0);
}

// ---- Metric card ----

pub struct Metric<'a> {
    pub glyph: &'a str,
    /// Icon tint and (with `highlight`) the card tint.
    pub accent: Color32,
    pub title: &'a str,
    pub value: String,
    pub value_color: Color32,
    /// Scope or context of the measurement ("in the selected folder", "whole profile").
    pub context: String,
    /// Tint the card with the accent (a notable value, e.g. growth).
    pub highlight: bool,
}

/// A clickable KPI card filling the current `ui` rectangle.
pub fn metric_card(ui: &mut Ui, id: &str, m: Metric) -> Response {
    let p = pal();
    let r = ui.max_rect();
    let resp = ui.interact(r, ui.id().with(id), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let fill = if m.highlight { tint(m.accent, 0.10) } else { p.surface };
    let stroke = if resp.hovered() {
        p.scrollbar
    } else if m.highlight {
        tint(m.accent, 0.45)
    } else {
        p.border
    };
    let painter = ui.painter();
    painter.rect(r, CornerRadius::same(RADIUS), fill, Stroke::new(1.0, stroke), StrokeKind::Inside);
    if r.height() < 90.0 {
        // Compact card (a dense KPI strip): smaller tile, title / value / context stacked tight.
        let tile = Rect::from_min_size(Pos2::new(r.left() + 12.0, r.center().y - 15.0), Vec2::splat(30.0));
        painter.rect_filled(tile, CornerRadius::same(RADIUS_SMALL + 1), tint(m.accent, 0.20));
        painter.text(tile.center(), Align2::CENTER_CENTER, m.glyph, FontId::new(15.0, egui::FontFamily::Name("icons".into())), m.accent);
        let x = tile.right() + 11.0;
        let w = (r.right() - 10.0 - x).max(10.0);
        let top = r.center().y - 30.0;
        let title = fit(ui, m.title, theme::regular(12.0), p.text_secondary, w);
        let value = fit(ui, m.value.clone(), semibold(21.0), m.value_color, w);
        let ctx = fit(ui, m.context.clone(), theme::regular(theme::SIZE_SMALL), p.text_muted, w);
        let cut = title.elided || value.elided || ctx.elided;
        painter.galley(Pos2::new(x, top), title, p.text_secondary);
        painter.galley(Pos2::new(x, top + 15.0), value, m.value_color);
        painter.galley(Pos2::new(x, top + 44.0), ctx, p.text_muted);
        // A narrow card cuts its texts; the whole card on hover.
        return if cut { resp.on_hover_text(format!("{}: {}\n{}", m.title, m.value, m.context)) } else { resp };
    }
    // Icon tile.
    let tile = Rect::from_min_size(r.min + Vec2::new(16.0, 16.0), Vec2::splat(36.0));
    painter.rect_filled(tile, CornerRadius::same(RADIUS_SMALL + 2), tint(m.accent, 0.20));
    painter.text(tile.center(), Align2::CENTER_CENTER, m.glyph, FontId::new(18.0, egui::FontFamily::Name("icons".into())), m.accent);
    let x = tile.right() + 14.0;
    let w = (r.right() - 14.0 - x).max(10.0);
    let title = fit(ui, m.title, theme::regular(12.5), p.text_secondary, w);
    painter.galley(Pos2::new(x, r.top() + 15.0), title, p.text_secondary);
    let value = fit(ui, m.value, semibold(theme::SIZE_METRIC), m.value_color, w);
    painter.galley(Pos2::new(x, r.top() + 33.0), value, m.value_color);
    let ctx = fit(ui, m.context, theme::regular(theme::SIZE_SMALL + 0.5), p.text_muted, w);
    painter.galley(Pos2::new(x, r.top() + 72.0), ctx, p.text_muted);
    resp
}

// ---- Controls ----

/// Segmented control. Returns true when the value changed.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, String)]) -> bool {
    let p = pal();
    let font = theme::regular(12.5);
    let galleys: Vec<Arc<Galley>> = options.iter().map(|(_, t)| ui.painter().layout_no_wrap(t.clone(), font.clone(), p.text)).collect();
    let pad = 12.0;
    let h = 28.0;
    let width: f32 = galleys.iter().map(|g| g.size().x + 2.0 * pad).sum::<f32>() + 4.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, h), Sense::hover());
    ui.painter().rect(rect, CornerRadius::same(RADIUS_SMALL + 1), p.sidebar, Stroke::new(1.0, p.border), StrokeKind::Inside);
    let mut x = rect.left() + 2.0;
    let mut changed = false;
    for ((v, label), g) in options.iter().zip(galleys) {
        let w = g.size().x + 2.0 * pad;
        let seg = Rect::from_min_size(Pos2::new(x, rect.top() + 2.0), Vec2::new(w, h - 4.0));
        let resp = ui.interact(seg, ui.id().with(("seg", label)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let selected = *value == *v;
        if selected {
            ui.painter().rect_filled(seg, CornerRadius::same(RADIUS_SMALL), p.selected);
        } else if resp.hovered() {
            ui.painter().rect_filled(seg, CornerRadius::same(RADIUS_SMALL), p.hover);
        }
        let color = if selected { p.selected_text } else { p.text_secondary };
        ui.painter().galley(seg.center() - g.size() / 2.0, g, color);
        if resp.clicked() && !selected {
            *value = *v;
            changed = true;
        }
        x += w;
    }
    changed
}

/// Sidebar entry. `badge` is shown only when expanded.
pub fn nav_item(ui: &mut Ui, glyph: &str, label: &str, badge: Option<&str>, selected: bool, collapsed: bool) -> Response {
    let p = pal();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, CornerRadius::same(RADIUS_SMALL + 1), p.selected);
    } else if resp.hovered() {
        painter.rect_filled(rect, CornerRadius::same(RADIUS_SMALL + 1), p.hover);
    }
    let fg = if selected { p.selected_text } else { p.text_secondary };
    let icon_font = FontId::new(theme::SIZE_ICON, egui::FontFamily::Name("icons".into()));
    if collapsed {
        painter.text(rect.center(), Align2::CENTER_CENTER, glyph, icon_font, fg);
        return resp.on_hover_text(label);
    }
    painter.text(Pos2::new(rect.left() + 20.0, rect.center().y), Align2::CENTER_CENTER, glyph, icon_font, fg);
    let label_color = if selected { p.text } else { p.text_secondary };
    let mut right = rect.right() - 10.0;
    let font = if selected { semibold(theme::SIZE_BODY) } else { theme::regular(theme::SIZE_BODY) };
    let label_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), label_color).size().x;
    // The badge yields to the label when both do not fit.
    let badge = badge.filter(|b| {
        let bw = ui.painter().layout_no_wrap(b.to_string(), theme::regular(11.0), p.text_muted).size().x;
        rect.left() + 38.0 + label_w + 10.0 + bw <= right
    });
    if let Some(b) = badge {
        let g = ui.painter().layout_no_wrap(b.to_string(), theme::regular(11.0), p.text_muted);
        right -= g.size().x;
        ui.painter().galley(Pos2::new(right, rect.center().y - g.size().y / 2.0), g, p.text_muted);
        right -= 8.0;
    }
    let g = fit(ui, label, font, label_color, right - (rect.left() + 38.0));
    ui.painter().galley(Pos2::new(rect.left() + 38.0, rect.center().y - g.size().y / 2.0), g, label_color);
    resp
}

/// Colored dot for states and legends.
pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// Horizontal bar with a track.
pub fn hbar(ui: &mut Ui, frac: f32, width: f32, height: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    paint_bar(ui, rect, frac, color);
}

pub fn paint_bar(ui: &Ui, rect: Rect, frac: f32, color: Color32) {
    let r = CornerRadius::same((rect.height() / 2.0).min(255.0) as u8);
    ui.painter().rect_filled(rect, r, pal().track);
    let f = frac.clamp(0.0, 1.0);
    if f > 0.0 {
        let mut fill = rect;
        fill.set_width((rect.width() * f).max(rect.height()));
        ui.painter().rect_filled(fill, r, color);
    }
}

/// Centered placeholder for "no data yet", "not measured", "nothing found".
pub fn empty_state(ui: &mut Ui, glyph: &str, title: &str, text: &str) {
    let p = pal();
    ui.vertical_centered(|ui| {
        ui.add_space(8.0);
        ui.label(theme::icon_text(glyph, 22.0, p.text_muted));
        ui.label(egui::RichText::new(title).color(p.text_secondary));
        if !text.is_empty() {
            ui.label(egui::RichText::new(text).size(theme::SIZE_SMALL).color(p.text_muted));
        }
    });
}

/// "label  ›" link-style action.
pub fn link(ui: &mut Ui, text: &str) -> Response {
    let p = pal();
    let job = {
        let mut j = LayoutJob::default();
        let mut f = TextFormat::simple(theme::regular(13.0), p.primary);
        f.valign = Align::Center;
        j.append(text, 0.0, f);
        let mut i = TextFormat::simple(FontId::new(14.0, egui::FontFamily::Name("icons".into())), p.primary);
        i.valign = Align::Center;
        j.append(icon::ARROW_RIGHT, 6.0, i);
        j
    };
    ui.add(egui::Label::new(job).sense(Sense::click())).on_hover_cursor(CursorIcon::PointingHand)
}

// ---- Toolbars ----

/// A bar of controls above a table or list: one surface, groups that wrap to the next row
/// as whole units, never mid-label.
pub fn toolbar(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let p = pal();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            ui.horizontal_wrapped(|ui| {
                ui.set_row_height(30.0);
                add(ui);
            });
        });
    ui.add_space(8.0);
}

/// A labelled group in a [`toolbar`]: caption and control stay together, with a divider
/// before it unless it starts a row. The width is
/// remembered from the previous frame to decide whether the group still fits on this row.
pub fn group<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal();
    let key = ui.id().with(("tb_group", label));
    let known: Option<f32> = ui.data(|d| d.get_temp(key));
    let at_row_start = ui.cursor().min.x <= ui.max_rect().min.x + 1.0;
    match known {
        Some(w) if !at_row_start && ui.available_size_before_wrap().x < w + 17.0 => ui.end_row(),
        None => ui.ctx().request_repaint(),
        _ => {}
    }
    // Groups on one row are separated by a thin line; a wrapped group starts clean.
    if ui.cursor().min.x > ui.max_rect().min.x + 1.0 {
        divider(ui);
    }
    let r = ui.horizontal(|ui| {
        // Row height of the controls, so the caption centers on them.
        ui.set_min_height(30.0);
        ui.spacing_mut().item_spacing.x = 8.0;
        if !label.is_empty() {
            ui.label(egui::RichText::new(label).size(12.0).color(p.text_muted));
        }
        add(ui)
    });
    ui.data_mut(|d| d.insert_temp(key, r.response.rect.width()));
    r.inner
}

/// Thin vertical divider between toolbar groups.
pub fn divider(ui: &mut Ui) {
    let p = pal();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(9.0, 20.0), Sense::hover());
    ui.painter().vline(rect.center().x, rect.y_range(), Stroke::new(1.0, p.border));
}

/// Toggle pill: a colored dot, text, optional value. Used for filters (artifact kinds).
pub fn toggle_chip(ui: &mut Ui, on: bool, color: Option<Color32>, text: &str, value: &str) -> Response {
    let p = pal();
    let font = theme::regular(12.5);
    let g = ui.painter().layout_no_wrap(text.to_string(), font.clone(), p.text);
    let v = (!value.is_empty()).then(|| ui.painter().layout_no_wrap(value.to_string(), theme::mono(11.5), p.text_muted));
    let dot_w = if color.is_some() { 14.0 } else { 0.0 };
    let w = 12.0 + dot_w + g.size().x + v.as_ref().map_or(0.0, |v| v.size().x + 8.0) + 12.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let (fill, stroke) = if on {
        (color.map_or(p.selected, |c| tint(c, 0.16)), color.map_or(p.primary, |c| tint(c, 0.55)))
    } else if resp.hovered() {
        (p.hover, p.border)
    } else {
        (Color32::TRANSPARENT, p.border)
    };
    ui.painter().rect(rect, CornerRadius::same(14), fill, Stroke::new(1.0, stroke), StrokeKind::Inside);
    let mut x = rect.left() + 12.0;
    if let Some(c) = color {
        ui.painter().circle_filled(Pos2::new(x + 4.0, rect.center().y), 4.0, if on { c } else { p.text_muted });
        x += dot_w;
    }
    let fg = if on { p.text } else { p.text_secondary };
    let gw = g.size().x;
    ui.painter().galley(Pos2::new(x, rect.center().y - g.size().y / 2.0), g, fg);
    if let Some(v) = v {
        ui.painter().galley(Pos2::new(x + gw + 8.0, rect.center().y - v.size().y / 2.0), v, p.text_muted);
    }
    resp
}

/// Small muted explanation under a toolbar; wraps, limited to a readable width.
pub fn note(ui: &mut Ui, text: &str) {
    let p = pal();
    ui.scope(|ui| {
        ui.set_max_width(ui.available_width().min(980.0));
        ui.add(egui::Label::new(egui::RichText::new(text).size(theme::SIZE_SMALL).color(p.text_muted)).wrap());
    });
    ui.add_space(6.0);
}

/// Colored one-line notice (warning, error, success) with an icon.
pub fn notice(ui: &mut Ui, glyph: &str, color: Color32, text: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(theme::icon_text(glyph, 14.0, color));
        ui.label(egui::RichText::new(text).size(12.5).color(color));
    });
}

/// Summary line above results: a strong value and muted details.
pub fn summary(ui: &mut Ui, strong: &str, details: &str) {
    let p = pal();
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(strong).font(semibold(14.0)).color(p.text));
        if !details.is_empty() {
            ui.label(egui::RichText::new(details).size(12.5).color(p.text_muted));
        }
    });
    ui.add_space(4.0);
}

/// Rounded progress bar with a moving highlight when the total is unknown.
pub fn progress_bar(ui: &mut Ui, frac: Option<f32>, width: f32, height: f32, color: Color32) {
    let p = pal();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let r = CornerRadius::same((height / 2.0) as u8);
    ui.painter().rect_filled(rect, r, p.track);
    match frac {
        Some(f) => {
            let f = f.clamp(0.0, 1.0);
            if f > 0.0 {
                let w = (rect.width() * f).max(height);
                ui.painter().rect_filled(Rect::from_min_size(rect.min, Vec2::new(w, height)), r, color);
            }
        }
        None => {
            let t = ui.input(|i| i.time) as f32;
            let seg = rect.width() * 0.28;
            let x = rect.left() - seg + (t * 0.6).fract() * (rect.width() + seg);
            let a = x.max(rect.left());
            let b = (x + seg).min(rect.right());
            if b > a {
                ui.painter().rect_filled(Rect::from_x_y_ranges(a..=b, rect.y_range()), r, color);
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
    }
}

// ---- Tables ----

/// A column of a [`table_header`] / [`table_row`] table. `width` 0 takes the rest.
#[derive(Clone)]
pub struct Col {
    pub title: String,
    pub width: f32,
    pub right: bool,
    /// A number, a size or a time: the first click on its header sorts it descending.
    pub desc_first: bool,
}

impl Col {
    pub fn new(title: impl Into<String>, width: f32) -> Self {
        Self { title: title.into(), width, right: false, desc_first: false }
    }
    pub fn right(mut self) -> Self {
        self.right = true;
        self
    }
    /// Sorts descending on the first click (numbers, sizes, times); text sorts ascending.
    pub fn num(mut self) -> Self {
        self.desc_first = true;
        self
    }
}

// ---- Sorting ----

/// The sort of a table: (column, descending); `None` keeps the order the rows came in.
pub type TableSort = Option<(usize, bool)>;

/// What a row is sorted by in one column. `None` (unknown, empty) is last in both directions.
#[derive(Clone, Debug, PartialEq)]
pub enum SortKey {
    Num(f64),
    /// Already lowercased: compare with [`SortKey::text`].
    Text(String),
    None,
}

impl SortKey {
    /// Text, case-insensitive; empty or "—" is unknown.
    pub fn text(s: &str) -> Self {
        let t = s.trim();
        if t.is_empty() || t == "—" {
            SortKey::None
        } else {
            SortKey::Text(t.to_lowercase())
        }
    }
    pub fn num(v: impl Into<f64>) -> Self {
        SortKey::Num(v.into())
    }
    /// A count or a size (u64 does not convert into f64 losslessly; sizes do not need it).
    pub fn n(v: u64) -> Self {
        SortKey::Num(v as f64)
    }
    pub fn opt(v: Option<u64>) -> Self {
        v.map_or(SortKey::None, SortKey::n)
    }
    /// A Unix time or a minute stamp where 0 means "unknown".
    pub fn stamp(v: i64) -> Self {
        if v == 0 {
            SortKey::None
        } else {
            SortKey::Num(v as f64)
        }
    }
}

/// Compares two keys: the direction applies to known values only, unknown ones stay last;
/// numbers come before text when a column mixes them.
pub fn cmp_keys(a: &SortKey, b: &SortKey, desc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    let o = match (a, b) {
        (SortKey::None, SortKey::None) => return Equal,
        (SortKey::None, _) => return Greater,
        (_, SortKey::None) => return Less,
        (SortKey::Num(x), SortKey::Num(y)) => x.total_cmp(y),
        (SortKey::Text(x), SortKey::Text(y)) => x.cmp(y),
        (SortKey::Num(_), SortKey::Text(_)) => return Less,
        (SortKey::Text(_), SortKey::Num(_)) => return Greater,
    };
    if desc {
        o.reverse()
    } else {
        o
    }
}

/// Sorts `rows` by `key(row, column)`; stable, so equal keys keep the incoming order (give the
/// rows a fixed order first where they are listed again and again). `None` leaves them be.
pub fn sort_rows<T>(rows: &mut Vec<T>, sort: TableSort, key: impl Fn(&T, usize) -> SortKey) {
    let Some((col, desc)) = sort else { return };
    let mut keyed: Vec<(SortKey, T)> = rows.drain(..).map(|r| (key(&r, col), r)).collect();
    keyed.sort_by(|a, b| cmp_keys(&a.0, &b.0, desc));
    rows.extend(keyed.into_iter().map(|(_, r)| r));
}

/// The sort after a click on `clicked`: the same column flips, another one starts descending
/// for numbers, sizes and times (`desc_first`) and ascending for text.
pub fn toggle_sort(cur: TableSort, clicked: usize, desc_first: bool) -> TableSort {
    match cur {
        Some((c, d)) if c == clicked => Some((c, !d)),
        _ => Some((clicked, desc_first)),
    }
}

fn sort_id(table: &str) -> egui::Id {
    egui::Id::new(("table_sort", table))
}

/// The sort of the table `table`, kept in the UI memory between frames (`default` until a
/// header is clicked).
pub fn sort_state(ui: &Ui, table: &str, default: TableSort) -> TableSort {
    ui.data(|d| d.get_temp::<TableSort>(sort_id(table))).unwrap_or(default)
}

/// Stores a sort and draws the next frame with it at once.
pub fn set_sort_state(ui: &Ui, table: &str, sort: TableSort) {
    ui.data_mut(|d| d.insert_temp(sort_id(table), sort));
    ui.ctx().request_repaint();
}

/// [`table_header`] that sorts: shows `sort`, and a click stores the toggled sort of the table
/// `table` (read it with [`sort_state`] before sorting the rows).
pub fn sort_header(ui: &mut Ui, table: &str, cols: &[Col], sort: TableSort) {
    if let Some(c) = table_header(ui, cols, sort) {
        set_sort_state(ui, table, toggle_sort(sort, c, cols[c].desc_first));
    }
}

pub const ROW_H: f32 = 30.0;
const CELL_PAD: f32 = 10.0;

/// Cell rectangles of a row, left to right; the flexible column takes what is left.
pub fn col_rects(row: Rect, cols: &[Col]) -> Vec<Rect> {
    let fixed: f32 = cols.iter().map(|c| c.width).sum();
    let flex = cols.iter().filter(|c| c.width == 0.0).count().max(1) as f32;
    let extra = ((row.width() - fixed) / flex).max(60.0);
    let mut x = row.left();
    cols.iter()
        .map(|c| {
            let w = if c.width == 0.0 { extra } else { c.width };
            let r = Rect::from_min_max(Pos2::new(x, row.top()), Pos2::new((x + w).min(row.right()), row.bottom()));
            x += w;
            r
        })
        .collect()
}

/// Header row: muted captions on the header color. `sorted` = (column, descending) gets an
/// arrow; returns the clicked column.
pub fn table_header(ui: &mut Ui, cols: &[Col], sorted: Option<(usize, bool)>) -> Option<usize> {
    let p = pal();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius { nw: RADIUS, ne: RADIUS, sw: 0, se: 0 }, p.table_header);
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.border));
    let mut clicked = None;
    // Several tables can share a parent (two columns): key the header by its position.
    let base = egui::Id::new(("th", rect.min.x as i32, rect.min.y as i32));
    for (i, (c, r)) in cols.iter().zip(col_rects(rect, cols)).enumerate() {
        if c.title.is_empty() {
            continue;
        }
        let on = sorted.is_some_and(|(s, _)| s == i);
        let resp = ui.interact(r, base.with(i), Sense::click());
        let color = if on || resp.hovered() { p.text } else { p.text_muted };
        let mut text = c.title.clone();
        if let Some((_, desc)) = sorted.filter(|_| on) {
            text.push_str(if desc { " ↓" } else { " ↑" });
        }
        let g = fit(ui, text, theme::regular(11.5), color, r.width() - 2.0 * CELL_PAD);
        let x = if c.right { r.right() - CELL_PAD - g.size().x } else { r.left() + CELL_PAD };
        ui.painter().galley(Pos2::new(x, r.center().y - g.size().y / 2.0), g, color);
        if resp.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

/// Background of one row (hover, selection, a line under it); returns its rect and response.
pub fn table_row(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, selected: bool) -> (Rect, Response) {
    let p = pal();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::hover());
    // Drag too: rows of files can be dragged out of the app (ui::select).
    let resp = ui.interact(rect, ui.id().with(("tr", id)), Sense::click_and_drag());
    if selected {
        ui.painter().rect_filled(rect, CornerRadius::ZERO, p.selected);
        ui.painter().vline(rect.left() + 1.0, rect.y_range(), Stroke::new(2.0, p.primary));
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::ZERO, p.hover);
    }
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, tint(p.border, 0.6)));
    (rect, resp)
}

/// Text in a cell, one line, cut with "…".
pub fn cell(ui: &Ui, r: Rect, text: &str, font: FontId, color: Color32, right: bool) {
    let g = fit(ui, text, font, color, r.width() - 2.0 * CELL_PAD);
    let x = if right { r.right() - CELL_PAD - g.size().x } else { r.left() + CELL_PAD };
    ui.painter().galley(Pos2::new(x, r.center().y - g.size().y / 2.0), g, color);
}

/// Size cell: a relative bar on the left, the value right-aligned.
pub fn size_cell(ui: &Ui, r: Rect, frac: f32, value: &str, color: Color32) {
    let p = pal();
    let bar = Rect::from_min_size(Pos2::new(r.left() + CELL_PAD, r.center().y - 3.0), Vec2::new((r.width() * 0.38).min(70.0), 6.0));
    paint_bar(ui, bar, frac, color);
    cell(ui, r, value, theme::mono(12.0), p.text, true);
}

/// Small rounded label inside a cell or the inspector ("build", "log").
pub fn badge(ui: &Ui, pos: Pos2, text: &str, color: Color32) -> Rect {
    let g = ui.painter().layout_no_wrap(text.to_string(), theme::regular(11.0), color);
    let r = Rect::from_min_size(pos, Vec2::new(g.size().x + 12.0, 18.0));
    ui.painter().rect(r, CornerRadius::same(9), tint(color, 0.14), Stroke::new(1.0, tint(color, 0.5)), StrokeKind::Inside);
    ui.painter().galley(Pos2::new(r.left() + 6.0, r.center().y - g.size().y / 2.0), g, color);
    r
}

/// Table frame: a surface with the header and the rows inside, clipped to the radius.
pub fn table_frame<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::same(1))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui)
        })
        .inner
}

/// Header caption for `egui_extras` tables: muted, clickable (for sorting).
pub fn th(ui: &mut Ui, text: &str) -> Response {
    let p = pal();
    ui.add(egui::Label::new(egui::RichText::new(text).size(11.5).color(p.text_muted)).sense(Sense::click()).truncate())
}

/// [`th`] of column `col` of the table `table`: the arrow when it is sorted by it, and a click
/// stores the toggled sort (`desc_first` for numbers, sizes and times).
pub fn th_sort(ui: &mut Ui, table: &str, text: &str, col: usize, sort: TableSort, desc_first: bool) {
    let arrow = match sort {
        Some((c, true)) if c == col => " ↓",
        Some((c, false)) if c == col => " ↑",
        _ => "",
    };
    if th(ui, &format!("{text}{arrow}")).on_hover_cursor(CursorIcon::PointingHand).clicked() {
        set_sort_state(ui, table, toggle_sort(sort, col, desc_first));
    }
}

/// [`th_sort`] for an `egui::Grid`: the caption is never cut (a grid column takes its width
/// from its widest cell).
pub fn grid_th_sort(ui: &mut Ui, table: &str, text: &str, col: usize, sort: TableSort, desc_first: bool) {
    let p = pal();
    let arrow = match sort {
        Some((c, true)) if c == col => " ↓",
        Some((c, false)) if c == col => " ↑",
        _ => "",
    };
    let color = if sort.is_some_and(|s| s.0 == col) { p.text } else { p.text_muted };
    let r = ui.add(egui::Label::new(egui::RichText::new(format!("{text}{arrow}")).size(12.0).color(color)).sense(Sense::click()).extend());
    if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        set_sort_state(ui, table, toggle_sort(sort, col, desc_first));
    }
}

// ---- Inspector ----

/// Key / value line of an inspector.
/// Returns the value's response (for a hover text).
pub fn kv(ui: &mut Ui, key: &str, value: impl Into<egui::WidgetText>) -> Response {
    let p = pal();
    ui.horizontal(|ui| {
        ui.set_min_height(24.0);
        let (r, _) = ui.allocate_exact_size(Vec2::new(116.0, 18.0), Sense::hover());
        let g = fit(ui, key, theme::regular(12.0), p.text_muted, r.width());
        ui.painter().galley(Pos2::new(r.left(), r.center().y - g.size().y / 2.0), g, p.text_muted);
        ui.add(egui::Label::new(value).wrap())
    })
    .inner
}

/// Full-width secondary action button with an icon (inspector actions).
pub fn wide_button(ui: &mut Ui, glyph: &str, text: &str, primary: bool) -> Response {
    let p = pal();
    let job = icon_job(glyph, text, if primary { p.selected_text } else { p.text });
    let b = egui::Button::new(job).min_size(Vec2::new(ui.available_width(), 32.0));
    let b = if primary { b.fill(p.selected).stroke(Stroke::new(1.0, tint(p.primary, 0.6))) } else { b };
    ui.add(b)
}

// ---- Charts ----

/// "Nice" axis step for a range split into about `n` intervals.
pub fn nice_step(range: f64, n: usize) -> f64 {
    let raw = (range / n.max(1) as f64).max(1.0);
    let mag = 10f64.powf(raw.log10().floor());
    let f = raw / mag;
    let nice = if f <= 1.0 {
        1.0
    } else if f <= 2.0 {
        2.0
    } else if f <= 2.5 {
        2.5
    } else if f <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * mag
}

/// "−5 min", "−4 h", "now".
pub fn ago_label(minutes: usize, lang: Lang) -> String {
    if minutes == 0 {
        return lang.t("now", "сейчас").to_string();
    }
    if minutes.is_multiple_of(60) {
        match lang {
            Lang::En => format!("−{} h", minutes / 60),
            Lang::Ru => format!("−{} ч", minutes / 60),
        }
    } else {
        match lang {
            Lang::En => format!("−{minutes} min"),
            Lang::Ru => format!("−{minutes} мин"),
        }
    }
}

/// A treemap tile with a label, filling `rect`. Returns its response.
pub fn tile(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, rect: Rect, color: Color32, title: &str, value: &str, sub: &str) -> Response {
    let p = pal();
    let r = rect.shrink(2.0);
    let resp = ui.interact(r, ui.id().with(id), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let fill = if resp.hovered() { tint(color, 0.55) } else { tint(color, 0.40) };
    ui.painter().rect(r, CornerRadius::same(RADIUS_SMALL + 1), fill, Stroke::new(1.0, tint(color, 0.75)), StrokeKind::Inside);
    if r.width() > 54.0 && r.height() > 30.0 {
        let w = r.width() - 16.0;
        let mut y = r.top() + 8.0;
        let t = fit(ui, title, theme::regular(12.0), p.text, w);
        let th = t.size().y;
        ui.painter().galley(Pos2::new(r.left() + 8.0, y), t, p.text);
        y += th + 1.0;
        if r.height() > 50.0 {
            let v = fit(ui, value, semibold(if r.height() > 90.0 && r.width() > 110.0 { 20.0 } else { 14.0 }), p.text, w);
            let vh = v.size().y;
            ui.painter().galley(Pos2::new(r.left() + 8.0, y), v, p.text);
            y += vh + 1.0;
        }
        if r.height() > 84.0 && !sub.is_empty() {
            let s = fit(ui, sub, theme::regular(11.0), p.text_secondary, w);
            ui.painter().galley(Pos2::new(r.left() + 8.0, y), s, p.text_secondary);
        }
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_steps() {
        assert_eq!(nice_step(100.0, 4), 25.0);
        assert_eq!(nice_step(1000.0, 4), 250.0);
        assert_eq!(nice_step(7.0, 4), 2.0);
        assert_eq!(nice_step(0.0, 4), 1.0);
    }

    #[test]
    fn sort_numbers_and_unknown_last() {
        let mut rows = vec![(3u64, Some(5u64)), (1, None), (2, Some(9)), (4, Some(1))];
        sort_rows(&mut rows, Some((1, true)), |r, _| SortKey::opt(r.1));
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), [2, 3, 4, 1]);
        sort_rows(&mut rows, Some((1, false)), |r, _| SortKey::opt(r.1));
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), [4, 3, 2, 1]);
        // Large sizes compare as numbers, not as text.
        assert_eq!(cmp_keys(&SortKey::n(10_000_000_000), &SortKey::n(9), true), std::cmp::Ordering::Less);
        assert_eq!(SortKey::stamp(0), SortKey::None);
    }

    #[test]
    fn sort_text_case_insensitive() {
        let mut rows = vec!["beta", "", "Alpha", "—", "alpha2", "Gamma"];
        sort_rows(&mut rows, Some((0, false)), |r, _| SortKey::text(r));
        assert_eq!(rows, ["Alpha", "alpha2", "beta", "Gamma", "", "—"]);
        sort_rows(&mut rows, Some((0, true)), |r, _| SortKey::text(r));
        assert_eq!(rows, ["Gamma", "beta", "alpha2", "Alpha", "", "—"]);
    }

    #[test]
    fn sort_none_and_ties_keep_order() {
        let mut rows = vec![(1, 5), (2, 5), (3, 1)];
        sort_rows(&mut rows, None, |r, _| SortKey::n(r.1));
        assert_eq!(rows, [(1, 5), (2, 5), (3, 1)]);
        sort_rows(&mut rows, Some((0, true)), |r, _| SortKey::n(r.1));
        assert_eq!(rows, [(1, 5), (2, 5), (3, 1)]);
        sort_rows(&mut rows, Some((0, false)), |r, _| SortKey::n(r.1));
        assert_eq!(rows, [(3, 1), (1, 5), (2, 5)]);
    }

    #[test]
    fn sort_toggling() {
        // A new numeric column starts descending, a text one ascending; the same one flips.
        assert_eq!(toggle_sort(None, 2, true), Some((2, true)));
        assert_eq!(toggle_sort(None, 0, false), Some((0, false)));
        assert_eq!(toggle_sort(Some((2, true)), 2, true), Some((2, false)));
        assert_eq!(toggle_sort(Some((2, false)), 2, true), Some((2, true)));
        assert_eq!(toggle_sort(Some((2, false)), 1, false), Some((1, false)));
        assert_eq!(toggle_sort(Some((0, false)), 3, true), Some((3, true)));
    }

    #[test]
    fn ago_labels() {
        assert_eq!(ago_label(0, Lang::Ru), "сейчас");
        assert_eq!(ago_label(5, Lang::Ru), "−5 мин");
        assert_eq!(ago_label(240, Lang::En), "−4 h");
        assert_eq!(ago_label(90, Lang::En), "−90 min");
    }
}
