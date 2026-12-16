//! Oxide rack: graphite metal, one ember accent, and a heat scale for lifecycle state.
use eframe::egui::{
    self, Align2, Button, Color32, Context, FontId, Frame, Margin, Rect, Response, RichText, Sense,
    Stroke, TextStyle, Ui, text::LayoutJob, vec2,
};
use oxdeck_core::{AppLifecycleState as State, Workspace};

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Canvas and sidebar. Brand base `#0B0E14`.
pub const GRAPHITE: Color32 = rgb(11, 14, 20);
/// One step up: app modules and dialogs.
pub const MODULE: Color32 = rgb(17, 21, 29);
/// Hovered or selected module.
pub const MODULE_LIT: Color32 = rgb(23, 28, 38);
/// Recessed: inputs and meter tracks.
pub const INSET: Color32 = rgb(7, 9, 13);
/// Hairline seams, white at ~7% and ~12%.
pub const SEAM: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
pub const SEAM_STRONG: Color32 = Color32::from_rgba_premultiplied(31, 31, 31, 31);
/// Text: primary, supporting, metadata.
pub const INK: Color32 = rgb(230, 237, 243);
pub const INK_2: Color32 = rgb(160, 171, 186);
pub const INK_3: Color32 = rgb(104, 115, 131);
/// The single accent. Also the "hot" end of the heat scale.
pub const EMBER: Color32 = rgb(247, 76, 0);
/// Heat scale for throttled, suspended and trimmed apps.
pub const AMBER: Color32 = rgb(227, 160, 8);
pub const FROST: Color32 = rgb(125, 180, 230);
pub const ASH: Color32 = rgb(138, 148, 166);
pub const WARN: Color32 = rgb(255, 128, 112);

pub fn modifier() -> &'static str {
    if cfg!(target_os = "macos") {
        "Option"
    } else {
        "Alt"
    }
}

/// Programs in terminals use symbols that the bundled fonts lack.
fn add_symbols(ctx: &Context) {
    let path = if cfg!(target_os = "macos") {
        "/System/Library/Fonts/Apple Symbols.ttf".into()
    } else {
        let root = std::env::var_os("SystemRoot").unwrap_or_default();
        std::path::Path::new(&root).join("Fonts/seguisym.ttf")
    };
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    let data = std::sync::Arc::new(egui::FontData::from_owned(bytes));
    fonts.font_data.insert("symbols".into(), data);
    for family in fonts.families.values_mut() {
        family.push("symbols".into());
    }
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &Context) {
    add_symbols(ctx);
    let mut v = egui::Visuals::dark();
    v.override_text_color = Some(INK);
    v.panel_fill = GRAPHITE;
    v.window_fill = MODULE;
    v.window_stroke = Stroke::new(1_f32, SEAM_STRONG);
    v.window_corner_radius = 12.into();
    v.window_shadow = egui::Shadow {
        offset: [0, 16],
        blur: 40,
        spread: 0,
        color: Color32::from_black_alpha(150),
    };
    v.popup_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(120),
    };
    v.menu_corner_radius = 8.into();
    v.extreme_bg_color = INSET;
    v.faint_bg_color = MODULE;
    v.hyperlink_color = EMBER;
    v.selection.bg_fill = EMBER.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1_f32, EMBER);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1_f32, SEAM);
    v.widgets.noninteractive.corner_radius = 6.into();
    for (w, fill) in [
        (&mut v.widgets.inactive, MODULE_LIT),
        (&mut v.widgets.hovered, rgb(31, 37, 49)),
        (&mut v.widgets.active, rgb(39, 46, 60)),
        (&mut v.widgets.open, rgb(31, 37, 49)),
    ] {
        w.weak_bg_fill = fill;
        w.bg_fill = fill;
        w.corner_radius = 6.into();
        w.bg_stroke = Stroke::NONE;
    }
    // Only checkbox and slider wells use bg_fill. Keep an empty box visible on MODULE.
    v.widgets.inactive.bg_fill = rgb(52, 60, 76);
    v.widgets.hovered.bg_stroke = Stroke::new(1_f32, SEAM_STRONG);
    v.widgets.active.bg_stroke = Stroke::new(1_f32, SEAM_STRONG);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(11.)),
            (TextStyle::Body, FontId::proportional(13.5)),
            (TextStyle::Button, FontId::proportional(13.)),
            (TextStyle::Heading, FontId::proportional(20.)),
            (TextStyle::Monospace, FontId::monospace(12.)),
        ]
        .into();
        s.spacing.item_spacing = vec2(8., 6.);
        s.spacing.button_padding = vec2(11., 5.);
        s.spacing.interact_size.y = 28.;
        s.spacing.menu_margin = Margin::same(6);
        s.spacing.window_margin = Margin::same(20);
    });
}

pub fn color(ws: &Workspace) -> Color32 {
    Color32::from_hex(&ws.color_hex).unwrap_or(EMBER)
}

/// Label and heat colour for a lifecycle state.
pub fn thermal(state: State) -> (&'static str, Color32) {
    match state {
        State::Stopped => ("STOPPED", INK_3),
        State::Active => ("ACTIVE", EMBER),
        State::Background => ("ECO", AMBER),
        State::Frozen => ("FROZEN", FROST),
        State::Reclaimed => ("RECLAIMED", ASH),
    }
}

/// Filled neutral control.
pub fn button(label: &str) -> Button<'_> {
    Button::new(RichText::new(label)).min_size(vec2(0., 28.))
}

/// Quiet control: no fill until hovered.
pub fn ghost(label: &str) -> Button<'_> {
    Button::new(RichText::new(label).color(INK_2))
        .frame_when_inactive(false)
        .min_size(vec2(0., 28.))
}

/// The one ember action per view.
pub fn primary(label: &str) -> Button<'_> {
    Button::new(RichText::new(label).strong().color(GRAPHITE))
        .fill(EMBER)
        .min_size(vec2(72., 30.))
}

/// Dialog frame.
pub fn surface() -> Frame {
    Frame::new()
        .fill(MODULE)
        .stroke((1., SEAM_STRONG))
        .corner_radius(12)
        .inner_margin(22)
}

/// Small tracked uppercase caption.
pub fn caption(text: &str) -> RichText {
    RichText::new(text)
        .size(10.5)
        .strong()
        .color(INK_3)
        .extra_letter_spacing(0.8)
}

/// Memory as (value, unit) so the unit can be set quieter.
pub fn bytes(n: u64) -> (String, &'static str) {
    let mib = n as f64 / 1_048_576.;
    if mib >= 1024. {
        (format!("{:.2}", mib / 1024.), "GiB")
    } else {
        (format!("{mib:.0}"), "MiB")
    }
}

/// Single-line text clipped with an ellipsis.
pub fn clipped(text: &str, font: FontId, color: Color32, width: f32) -> LayoutJob {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(8.));
    job
}

pub fn logo(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(22., 22.), Sense::hover());
    for i in 0..3 {
        let offset = i as f32;
        let at = rect.left_top() + vec2(2.5 * (2. - offset), 2. + 7. * offset);
        ui.painter().rect_filled(
            Rect::from_min_size(at, vec2(16., 4.5)),
            1.5,
            EMBER.gamma_multiply(1. - 0.25 * offset),
        );
    }
}

pub fn monogram(ui: &mut Ui, label: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    ui.painter().rect_filled(rect, 8, MODULE_LIT);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label.chars().next().unwrap_or('?').to_uppercase(),
        FontId::proportional(size * 0.5),
        INK_2,
    );
}

/// Thin horizontal meter on a recessed track.
pub fn meter(ui: &mut Ui, width: f32, fraction: f32, tone: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 14.), Sense::hover());
    let track = Rect::from_center_size(rect.center(), vec2(width, 4.));
    ui.painter().rect_filled(track, 2, INSET);
    let mut fill = track;
    fill.set_width(width * fraction.clamp(0., 1.));
    if fill.width() > 0.5 {
        ui.painter().rect_filled(fill, 2, tone);
    }
    response
}

pub fn banner(ui: &mut Ui, message: &str) {
    Frame::new()
        .fill(WARN.gamma_multiply(0.08))
        .stroke((1., WARN.gamma_multiply(0.3)))
        .corner_radius(8)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(message).color(WARN));
        });
}

/// Small drawn icons. The bundled font has no matching glyphs.
#[derive(Clone, Copy)]
pub enum Glyph {
    Right,
    Below,
    Zoom,
    Close,
    Plus,
    Terminal,
}

pub fn glyph(ui: &mut Ui, kind: Glyph, label: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(24., 22.), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    let lit = response.hovered() || response.has_focus();
    if lit {
        ui.painter().rect_filled(rect, 5, rgb(31, 37, 49));
    }
    let stroke = Stroke::new(1.2_f32, if lit { INK } else { INK_2 });
    let p = ui.painter();
    let r = Rect::from_center_size(rect.center(), vec2(11., 11.));
    let c = r.center();
    match kind {
        Glyph::Right | Glyph::Below | Glyph::Zoom => {
            p.rect_stroke(r, 1.5, stroke, egui::StrokeKind::Middle);
            match kind {
                Glyph::Right => p.vline(c.x, r.y_range(), stroke),
                Glyph::Below => p.hline(r.x_range(), c.y, stroke),
                _ => p.rect_filled(r.shrink(3.), 0, stroke.color),
            };
        }
        Glyph::Close => {
            let r = r.shrink(1.);
            p.line_segment([r.left_top(), r.right_bottom()], stroke);
            p.line_segment([r.right_top(), r.left_bottom()], stroke);
        }
        Glyph::Terminal => crate::terminal::mark(p, r, stroke),
        Glyph::Plus => {
            p.vline(c.x, r.y_range(), stroke);
            p.hline(r.x_range(), c.y, stroke);
        }
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(label)
}
