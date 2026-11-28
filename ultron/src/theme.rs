//! Ultron's visual identity.
//!
//! Ultron (Marvel Cinematic Universe) is a self-aware roboticist creation:
//! a body of polished gun-metal plating, exposed hydraulics and a glowing
//! crimson reactor in his chest that swells with his mood. The theme below
//! reproduces that language:
//!
//!  * near-black graphite panels with a faint cold-blue cast
//!  * crimson/ember accent ("the song of my heart" — the reactor glow)
//!  * etched horizontal scan lines, like an HUD projected on steel
//!  * a hexagonal reactor core that breathes when Ultron is awake
//!
//! All values are computed from a single hue/glow pair so the theme is fully
//! customisable at runtime without recompiling.

use egui::{Color32, Pos2, Stroke, Vec2};

/// A palette derived from the user's theme configuration.
#[derive(Debug, Clone, Copy)]
pub struct UltronPalette {
    /// Deepest background — the void behind the plating.
    pub void: Color32,
    /// Main panel background.
    pub panel: Color32,
    /// Slightly raised panel.
    pub panel_raised: Color32,
    /// Panel border.
    pub border: Color32,
    /// Bright border used for focused elements.
    pub border_bright: Color32,
    /// Primary text.
    pub text: Color32,
    /// Secondary/dimmed text.
    pub text_dim: Color32,
    /// The reactor accent colour.
    pub accent: Color32,
    /// A hot, near-white version of the accent.
    pub accent_hot: Color32,
    /// Cold secondary used for highlights and data lines.
    pub cold: Color32,
    /// Grid line colour of the holographic backdrop.
    pub grid: Color32,
    /// Warning colour.
    pub warn: Color32,
}

impl UltronPalette {
    /// Build a palette from the configurable hue (in degrees) and glow.
    pub fn from_config(accent_hue: f32, glow: f32, light: bool) -> Self {
        let accent = hsv_to_rgb(accent_hue, 0.85, 0.95);
        let accent_hot = hsv_to_rgb(accent_hue, 0.35, 1.0);
        let cold = hsv_to_rgb((accent_hue + 186.0) % 360.0, 0.55, 0.85);

        if light {
            Self {
                void: Color32::from_rgb(228, 229, 233),
                panel: Color32::from_rgb(244, 244, 247),
                panel_raised: Color32::from_rgb(255, 255, 255),
                border: Color32::from_rgb(176, 178, 186),
                border_bright: accent,
                text: Color32::from_rgb(22, 24, 28),
                text_dim: Color32::from_rgb(96, 100, 110),
                accent,
                accent_hot,
                cold,
                grid: Color32::from_black_alpha(24),
                warn: Color32::from_rgb(190, 110, 20),
            }
        } else {
            let g = glow.clamp(0.0, 1.0);
            Self {
                void: Color32::from_rgb(6, 7, 10),
                panel: Color32::from_rgb(16, 18, 22),
                panel_raised: Color32::from_rgb(24, 27, 33),
                border: Color32::from_rgb(48, 53, 62),
                border_bright: accent,
                text: Color32::from_rgb(226, 230, 238),
                text_dim: Color32::from_rgb(133, 140, 152),
                accent: accent.gamma_multiply(0.55 + 0.45 * g),
                accent_hot,
                cold,
                grid: Color32::from_black_alpha(40),
                warn: Color32::from_rgb(226, 148, 42),
            }
        }
    }

    /// The default dark palette.
    pub fn default_dark() -> Self {
        Self::from_config(0.0, 0.65, false)
    }
}

/// Convert HSV (hue in degrees, saturation, value) to an RGB colour.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Color32 {
    let h = h.rem_euclid(360.0);
    let c = v * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Color32::from_rgb(
        (((r + m) * 255.0).round() as u8).min(255),
        (((g + m) * 255.0).round() as u8).min(255),
        (((b + m) * 255.0).round() as u8).min(255),
    )
}

/// Apply the Ultron theme to an [`egui::Style`].
pub fn apply(palette: &UltronPalette, ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let mut visuals = style.visuals.clone();
    visuals.panel_fill = palette.panel;
    visuals.window_fill = palette.panel;
    visuals.extreme_bg_color = palette.void;
    visuals.faint_bg_color = palette.panel_raised;
    visuals.code_bg_color = palette.void;
    visuals.hyperlink_color = palette.accent;
    visuals.selection.bg_fill = palette.accent.gamma_multiply(0.55);
    visuals.selection.stroke = Stroke::new(1.0, palette.accent);

    visuals.widgets.noninteractive.bg_fill = palette.panel_raised;
    visuals.widgets.noninteractive.weak_bg_fill = palette.panel_raised;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text_dim);

    visuals.widgets.inactive.bg_fill = palette.panel_raised;
    visuals.widgets.inactive.weak_bg_fill = palette.panel_raised;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text);

    visuals.widgets.hovered.bg_fill = palette.accent.gamma_multiply(0.30);
    visuals.widgets.hovered.weak_bg_fill = palette.accent.gamma_multiply(0.20);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.accent_hot);

    visuals.widgets.active.bg_fill = palette.accent.gamma_multiply(0.45);
    visuals.widgets.active.weak_bg_fill = palette.accent.gamma_multiply(0.32);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5, palette.accent_hot);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);

    visuals.widgets.open.bg_fill = palette.accent.gamma_multiply(0.25);
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, palette.accent);

    visuals.error_fg_color = palette.warn;
    visuals.warn_fg_color = palette.warn;

    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(8.0, 7.0);
    style.spacing.button_padding = Vec2::new(10.0, 6.0);
    style.spacing.menu_margin = egui::Margin::same(8);
    ctx.set_style(style);
}

/// Standard corner radius used across the panels.
pub fn radius(cfg: &crate::config::ThemeConfig) -> u8 {
    cfg.panel_radius.max(0.0).min(16.0) as u8
}

/// Paint the Ultron "reactor core": a breathing hexagonal emblem used as
/// the app logo and as the listening indicator.
pub fn paint_reactor(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    phase: f32,
    palette: &UltronPalette,
    intensity: f32,
) {
    let pulse = 0.5 + 0.5 * (phase * std::f32::consts::TAU).sin();
    let base = palette.accent.gamma_multiply(0.35 + 0.65 * pulse * intensity);

    // Outer glow.
    for (i, scale) in [1.7f32, 1.35].iter().enumerate() {
        let r = radius * scale;
        let alpha = if i == 0 { 26 } else { 46 };
        painter.circle_filled(center, r, base.gamma_multiply(alpha as f32 / 255.0));
    }

    // Hexagonal ring.
    let mut hex = Vec::new();
    for i in 0..6 {
        let a = std::f32::consts::PI / 6.0 + (i as f32) * std::f32::consts::TAU / 6.0;
        hex.push(Pos2::new(center.x + a.cos() * radius, center.y + a.sin() * radius));
    }
    painter.add(egui::Shape::convex_polygon(
        hex,
        palette.panel_raised,
        Stroke::new(2.0, base),
    ));

    // Inner core.
    painter.circle_filled(center, radius * 0.42, palette.accent_hot.gamma_multiply(0.9));
    painter.circle_stroke(
        center,
        radius * 0.42,
        Stroke::new(1.0, Color32::WHITE.gamma_multiply(0.35)),
    );
}

/// Paint the holographic grid backdrop used behind the main panels.
pub fn paint_grid(
    painter: &egui::Painter,
    rect: egui::Rect,
    spacing: f32,
    palette: &UltronPalette,
    offset: f32,
) {
    let spacing = spacing.max(8.0);
    let mut x = rect.min.x - (offset.rem_euclid(spacing));
    while x < rect.max.x {
        painter.line_segment(
            [Pos2::new(x, rect.min.y), Pos2::new(x, rect.max.y)],
            Stroke::new(1.0, palette.grid),
        );
        x += spacing;
    }
    let mut y = rect.min.y - (offset.rem_euclid(spacing));
    while y < rect.max.y {
        painter.line_segment(
            [Pos2::new(rect.min.x, y), Pos2::new(rect.max.x, y)],
            Stroke::new(1.0, palette.grid),
        );
        y += spacing;
    }
}

/// Paint horizontal scan lines over a rect (CRT / HUD effect).
pub fn paint_scanlines(painter: &egui::Painter, rect: egui::Rect, palette: &UltronPalette) {
    let mut y = rect.min.y;
    let step = 3.0;
    while y < rect.max.y {
        painter.line_segment(
            [Pos2::new(rect.min.x, y), Pos2::new(rect.max.x, y)],
            Stroke::new(1.0, Color32::from_black_alpha(26)),
        );
        y += step;
    }
    let _ = palette;
}

