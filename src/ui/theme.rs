//! The VRS DirectForce design system (`docs/vrs_directforce_design_system.md`, example page
//! `docs/vrs_wheelbase_profiles/code.html`) for egui: dark carbon-slate surfaces layered by tone,
//! racing crimson for the active item and primary actions, telemetry teal for connected hardware
//! and bound inputs, Afacad Flux / Instrument Sans / Source Code Pro type, pill navigation and
//! rounded cards.

use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Margin, Response, RichText, Sense, Stroke, StrokeKind, TextStyle, Ui, Vec2,
};

/// Dark palette (the app is dark-only: a pit-wall console).
pub mod color {
    use eframe::egui::Color32;

    const fn hex(rgb: u32) -> Color32 {
        Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
    }

    /// Racing crimson: active item, primary actions (`primary-container`).
    pub const ACCENT: Color32 = hex(0xE11D48);
    pub const ON_ACCENT: Color32 = hex(0xFFFAF9);
    /// Crimson tint for text and icons on dark surfaces (`primary`).
    pub const PRIMARY: Color32 = hex(0xFFB3B6);
    /// Telemetry teal: connected hardware, confirmed bindings (`tertiary`).
    pub const TEAL: Color32 = hex(0x74D8BD);
    pub const TEAL_CONTAINER: Color32 = hex(0x00836C);
    pub const ERROR: Color32 = hex(0xFFB4AB);
    pub const ERROR_CONTAINER: Color32 = hex(0x93000A);
    pub const WARNING: Color32 = hex(0xF59E0B);

    pub const SURFACE: Color32 = hex(0x10131A);
    pub const SURFACE_LOWEST: Color32 = hex(0x0B0E15);
    pub const SURFACE_LOW: Color32 = hex(0x191C23);
    pub const SURFACE_CONTAINER: Color32 = hex(0x1D2027);
    pub const SURFACE_HIGH: Color32 = hex(0x272A31);
    pub const SURFACE_HIGHEST: Color32 = hex(0x32353C);
    pub const ON_SURFACE: Color32 = hex(0xE0E2EC);
    /// Secondary text, helper copy, inactive navigation (`outline`).
    pub const OUTLINE: Color32 = hex(0xAC8889);
    /// Hairlines between control boundaries (`outline-variant`).
    pub const OUTLINE_VARIANT: Color32 = hex(0x5C3F40);
}

use color::*;

// ------------------------------------------------------------------------------------- fonts

const DISPLAY: &str = "display";
const HEADLINE: &str = "headline";
const LABEL: &str = "label";
const MONO_STRONG: &str = "mono-strong";
const ICONS: &str = "icons";

/// Material Symbols (outlined) used in the app; the embedded font only holds these.
pub mod icon {
    pub const SPEED: &str = "\u{E9E4}";
    pub const SETTINGS: &str = "\u{E8B8}";
    pub const USB: &str = "\u{E1E0}";
    pub const GAMEPAD: &str = "\u{E30F}";
    pub const TUNE: &str = "\u{E429}";
    pub const EXPLORE: &str = "\u{E87A}";
    pub const SPORTS_SCORE: &str = "\u{F06E}";
    pub const AUTORENEW: &str = "\u{E863}";
    pub const LAYERS: &str = "\u{E53B}";
    pub const PAUSE: &str = "\u{E034}";
    pub const PLAY: &str = "\u{E037}";
    pub const HISTORY: &str = "\u{E889}";
    pub const DOWNLOAD: &str = "\u{F090}";
}

fn family(name: &str) -> FontFamily {
    FontFamily::Name(name.into())
}

/// Register the three typefaces (embedded, OFL licensed, see `assets/fonts/`). egui's own fonts
/// stay as fallbacks for symbols and emoji.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, bytes: &'static [u8]| {
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    };
    add(
        DISPLAY,
        include_bytes!("../../assets/fonts/AfacadFlux-Bold.ttf"),
    );
    add(
        HEADLINE,
        include_bytes!("../../assets/fonts/AfacadFlux-SemiBold.ttf"),
    );
    add(
        "body",
        include_bytes!("../../assets/fonts/InstrumentSans-Regular.ttf"),
    );
    add(
        LABEL,
        include_bytes!("../../assets/fonts/InstrumentSans-SemiBold.ttf"),
    );
    add(
        "mono",
        include_bytes!("../../assets/fonts/SourceCodePro-Medium.ttf"),
    );
    add(
        MONO_STRONG,
        include_bytes!("../../assets/fonts/SourceCodePro-SemiBold.ttf"),
    );
    add(
        ICONS,
        include_bytes!("../../assets/fonts/MaterialSymbolsOutlined-subset.ttf"),
    );

    let fallbacks = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mono_fallbacks = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    // Every family can show the icons (they sit in a private-use range, so nothing clashes).
    let chain = |first: &str, rest: &[String]| {
        let mut v = vec![first.to_owned()];
        v.extend(rest.iter().cloned());
        v.push(ICONS.to_owned());
        v
    };
    fonts
        .families
        .insert(FontFamily::Proportional, chain("body", &fallbacks));
    fonts
        .families
        .insert(FontFamily::Monospace, chain("mono", &mono_fallbacks));
    for name in [DISPLAY, HEADLINE, LABEL] {
        fonts.families.insert(family(name), chain(name, &fallbacks));
    }
    fonts.families.insert(family(ICONS), vec![ICONS.to_owned()]);
    fonts
        .families
        .insert(family(MONO_STRONG), chain(MONO_STRONG, &mono_fallbacks));
    ctx.set_fonts(fonts);
}

// ------------------------------------------------------------------------------------ type scale

pub fn display_lg() -> FontId {
    FontId::new(40.0, family(DISPLAY))
}
pub fn headline_md() -> FontId {
    FontId::new(22.0, family(HEADLINE))
}
pub fn title_lg() -> FontId {
    FontId::new(18.0, family(LABEL))
}
pub fn title_md() -> FontId {
    FontId::new(15.0, family(LABEL))
}
pub fn label_lg() -> FontId {
    FontId::new(14.0, family(LABEL))
}
pub fn label_sm() -> FontId {
    FontId::new(11.0, family(LABEL))
}
pub fn body_md() -> FontId {
    FontId::new(14.0, FontFamily::Proportional)
}
pub fn body_sm() -> FontId {
    FontId::new(12.0, FontFamily::Proportional)
}
pub fn mono_sm() -> FontId {
    FontId::new(12.0, FontFamily::Monospace)
}

/// Helper text in `outline` colour.
pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).font(body_sm()).color(OUTLINE)
}

/// A tabular readout (`BTN 14`, `F9`, profile names in status rows).
pub fn mono(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).font(mono_sm())
}

// ------------------------------------------------------------------------------------- style

/// Fonts, colours, corner radii and spacing. Call once per window.
pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.set_visuals(visuals());
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::new(28.0, family(HEADLINE))),
            (TextStyle::Body, body_md()),
            (TextStyle::Button, label_lg()),
            (TextStyle::Small, body_sm()),
            (
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            ),
        ]
        .into();
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(14.0, 6.0);
        style.spacing.interact_size = Vec2::new(40.0, 30.0);
        style.spacing.combo_width = 180.0;
        style.spacing.window_margin = Margin::same(16);
        style.visuals = visuals();
    });
}

fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    v.dark_mode = true;
    v.panel_fill = SURFACE;
    v.window_fill = SURFACE_CONTAINER;
    v.window_stroke = Stroke::new(1.0, OUTLINE_VARIANT);
    v.window_corner_radius = CornerRadius::same(16);
    v.menu_corner_radius = CornerRadius::same(12);
    v.extreme_bg_color = SURFACE_LOWEST;
    v.faint_bg_color = SURFACE_LOW;
    v.code_bg_color = SURFACE_HIGH;
    v.hyperlink_color = PRIMARY;
    v.warn_fg_color = WARNING;
    v.error_fg_color = ERROR;
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = Stroke::new(1.0, ON_ACCENT);
    v.slider_trailing_fill = true;

    let hairline = Stroke::new(1.0, OUTLINE_VARIANT.gamma_multiply(0.6));
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = SURFACE_CONTAINER;
    w.noninteractive.weak_bg_fill = SURFACE_CONTAINER;
    w.noninteractive.bg_stroke = hairline;
    w.noninteractive.fg_stroke = Stroke::new(1.0, ON_SURFACE);
    w.noninteractive.corner_radius = CornerRadius::same(12);

    w.inactive.bg_fill = SURFACE_HIGH;
    w.inactive.weak_bg_fill = SURFACE_HIGH;
    w.inactive.bg_stroke = hairline;
    w.inactive.fg_stroke = Stroke::new(1.0, ON_SURFACE);
    w.inactive.corner_radius = CornerRadius::same(12);

    w.hovered.bg_fill = SURFACE_HIGHEST;
    w.hovered.weak_bg_fill = SURFACE_HIGHEST;
    w.hovered.bg_stroke = Stroke::new(1.0, OUTLINE);
    w.hovered.fg_stroke = Stroke::new(1.5, ON_SURFACE);
    w.hovered.corner_radius = CornerRadius::same(12);

    w.active.bg_fill = ACCENT;
    w.active.weak_bg_fill = ACCENT;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.fg_stroke = Stroke::new(1.5, ON_ACCENT);
    w.active.corner_radius = CornerRadius::same(12);

    w.open.bg_fill = SURFACE_HIGHEST;
    w.open.weak_bg_fill = SURFACE_HIGHEST;
    w.open.bg_stroke = Stroke::new(1.0, OUTLINE);
    w.open.fg_stroke = Stroke::new(1.0, ON_SURFACE);
    w.open.corner_radius = CornerRadius::same(12);
    v
}

// ------------------------------------------------------------------------------ building blocks

/// Configuration card: `surface-container`, 16 px corners, hairline border, 24 px padding.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(SURFACE_CONTAINER)
        .corner_radius(16)
        .stroke(Stroke::new(1.0, OUTLINE_VARIANT.gamma_multiply(0.4)))
        .inner_margin(24)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A block inside a card: `surface-container-low`, 12 px corners.
pub fn inset<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(SURFACE_LOW)
        .corner_radius(12)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Page title (display) with its description in `outline` colour.
pub fn page_header(ui: &mut Ui, title: &str, blurb: &str) {
    ui.label(RichText::new(title).font(display_lg()).color(ON_SURFACE));
    if !blurb.is_empty() {
        ui.label(RichText::new(blurb).font(body_md()).color(OUTLINE));
    }
    ui.add_space(16.0);
}

/// Section heading inside a card.
pub fn section(ui: &mut Ui, title: &str, blurb: &str) {
    ui.label(RichText::new(title).font(headline_md()).color(ON_SURFACE));
    if !blurb.is_empty() {
        ui.label(muted(blurb));
    }
    ui.add_space(8.0);
}

/// Primary action: crimson pill (`width` 0 = fit the text).
pub fn primary_button(ui: &mut Ui, text: &str, width: f32) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).font(label_lg()).color(ON_ACCENT))
            .fill(ACCENT)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(255))
            .min_size(Vec2::new(width, 36.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Secondary action: `surface-container-high` pill.
pub fn secondary_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).font(label_lg()).color(ON_SURFACE))
            .fill(SURFACE_HIGH)
            .stroke(Stroke::new(1.0, OUTLINE_VARIANT.gamma_multiply(0.5)))
            .corner_radius(CornerRadius::same(255))
            .min_size(Vec2::new(0.0, 32.0)),
    )
}

/// Status badge: teal when OK (connected), error colours otherwise.
pub fn status_badge(ui: &mut Ui, ok: bool, text: &str) {
    let (fg, bg) = if ok {
        (TEAL, TEAL_CONTAINER.gamma_multiply(0.25))
    } else {
        (ERROR, ERROR_CONTAINER.gamma_multiply(0.35))
    };
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, fg.gamma_multiply(0.3)))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                dot(ui, fg, 4.0);
                ui.label(RichText::new(text).font(label_sm()).color(fg));
            });
        });
}

/// A small coloured status dot.
pub fn dot(ui: &mut Ui, color: Color32, radius: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(radius * 2.0 + 2.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
}

/// The crimson "Active" pill.
pub fn active_pill(ui: &mut Ui) {
    Frame::new()
        .fill(ACCENT)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new("Active").font(label_sm()).color(ON_ACCENT));
        });
}

/// A small outlined pill in `fg` (e.g. the Auto / Manual mode in the history).
pub fn tag(ui: &mut Ui, text: &str, fg: Color32) {
    Frame::new()
        .fill(fg.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, fg.gamma_multiply(0.35)))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(label_sm()).color(fg));
        });
}

/// A label/value row in `outline` / mono, as in the rail's hardware card.
pub fn kv_row(ui: &mut Ui, key: &str, value: RichText) {
    ui.horizontal(|ui| {
        ui.label(muted(key));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(value);
        });
    });
}

/// Like [`kv_row`], but the value is cut with "..." when too long and `tip` shows on hover.
pub fn kv_row_tip(ui: &mut Ui, key: &str, value: RichText, tip: &str) {
    ui.horizontal(|ui| {
        ui.label(muted(key));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(egui::Label::new(value).truncate())
                .on_hover_text(tip);
        });
    });
}

/// Pill navigation item for the left rail. The active one sits on `surface-container-highest`
/// with a hairline and a crimson-tinted icon; others are `outline` text that lights up on hover.
pub fn nav_item(
    ui: &mut Ui,
    selected: bool,
    icon: &str,
    label: &str,
    badge: Option<String>,
) -> Response {
    let size = Vec2::new(ui.available_width(), 40.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();
    let radius = CornerRadius::same(255);
    if selected {
        painter.rect(
            rect,
            radius,
            SURFACE_HIGHEST,
            Stroke::new(1.0, OUTLINE_VARIANT.gamma_multiply(0.5)),
            StrokeKind::Inside,
        );
    } else if hovered {
        painter.rect_filled(rect, radius, SURFACE_HIGH);
    }
    let text_color = if selected || hovered {
        ON_SURFACE
    } else {
        OUTLINE
    };
    let icon_color = if selected { PRIMARY } else { text_color };
    let left = rect.left() + 16.0;
    painter.text(
        egui::pos2(left + 10.0, rect.center().y),
        Align2::CENTER_CENTER,
        icon,
        FontId::new(20.0, family(ICONS)),
        icon_color,
    );
    painter.text(
        egui::pos2(left + 30.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        label_lg(),
        text_color,
    );
    if let Some(badge) = badge {
        let galley = painter.layout_no_wrap(badge, label_sm(), ON_ACCENT);
        let w = galley.size().x + 16.0;
        let badge_rect = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 12.0 - w / 2.0, rect.center().y),
            Vec2::new(w, 20.0),
        );
        painter.rect_filled(badge_rect, radius, ACCENT);
        painter.galley(badge_rect.center() - galley.size() / 2.0, galley, ON_ACCENT);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// How a [`choice_card`] behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardState {
    /// Greyed out, not clickable (wheel base offline).
    Offline,
    Clickable,
    /// Another change is being applied: not clickable until it is done.
    Locked,
    /// This entry is being applied: spinner, not clickable.
    Applying,
}

/// A selectable card (profile, calibration): 2 px crimson border and an "Active" pill when
/// active, hairline otherwise; the footer shows `footer_key` / `footer_value`.
pub fn choice_card(
    ui: &mut Ui,
    size: Vec2,
    name: &str,
    active: bool,
    footer_key: &str,
    footer_value: (&str, Color32),
    state: CardState,
) -> Response {
    let enabled = state != CardState::Offline;
    let clickable = state == CardState::Clickable;
    let applying = state == CardState::Applying;
    let sense = if clickable {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let hovered = clickable && response.hovered() && !active;
    let painter = ui.painter();
    let stroke = if active {
        Stroke::new(2.0, ACCENT)
    } else if applying {
        Stroke::new(2.0, ACCENT.gamma_multiply(0.5))
    } else if hovered {
        Stroke::new(1.0, OUTLINE)
    } else {
        Stroke::new(1.0, OUTLINE_VARIANT.gamma_multiply(0.4))
    };
    let fill = if hovered {
        SURFACE_HIGH
    } else {
        SURFACE_CONTAINER
    };
    painter.rect(
        rect,
        CornerRadius::same(16),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    let inner = rect.shrink(16.0);

    // Name (wraps to the card width minus the pill or spinner).
    let pill_w = if applying {
        104.0
    } else if active {
        58.0
    } else {
        0.0
    };
    let name_galley = painter.layout(
        name.to_owned(),
        title_lg(),
        if enabled { ON_SURFACE } else { OUTLINE },
        (inner.width() - pill_w).max(40.0),
    );
    painter.galley(inner.left_top(), name_galley, ON_SURFACE);
    if active {
        let pill = egui::Rect::from_min_size(
            egui::pos2(inner.right() - 52.0, inner.top()),
            Vec2::new(52.0, 20.0),
        );
        painter.rect_filled(pill, CornerRadius::same(255), ACCENT);
        painter.text(
            pill.center(),
            Align2::CENTER_CENTER,
            "Active",
            label_sm(),
            ON_ACCENT,
        );
    }
    // Footer: hairline, then key / value.
    let footer_y = inner.bottom() - 8.0;
    painter.hline(
        inner.x_range(),
        footer_y - 14.0,
        Stroke::new(1.0, OUTLINE_VARIANT.gamma_multiply(0.3)),
    );
    painter.text(
        egui::pos2(inner.left(), footer_y),
        Align2::LEFT_CENTER,
        footer_key,
        body_sm(),
        OUTLINE,
    );
    painter.text(
        egui::pos2(inner.right(), footer_y),
        Align2::RIGHT_CENTER,
        footer_value.0,
        mono_sm(),
        footer_value.1,
    );
    if applying {
        // "Applying" with a spinner, where the "Active" pill will appear.
        let spot = egui::Rect::from_min_size(
            egui::pos2(inner.right() - 18.0, inner.top() + 1.0),
            Vec2::splat(18.0),
        );
        egui::Spinner::new()
            .size(18.0)
            .color(ACCENT)
            .paint_at(ui, spot);
        ui.painter().text(
            egui::pos2(spot.left() - 6.0, spot.center().y),
            Align2::RIGHT_CENTER,
            "Applying",
            label_sm(),
            PRIMARY,
        );
    }
    match state {
        CardState::Clickable if !active => response.on_hover_cursor(egui::CursorIcon::PointingHand),
        CardState::Locked | CardState::Applying => {
            response.on_hover_cursor(egui::CursorIcon::Progress)
        }
        _ => response,
    }
}
