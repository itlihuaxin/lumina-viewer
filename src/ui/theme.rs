use egui::{Color32, CornerRadius, Stroke, Style, Visuals};

use crate::model::ThemeMode;

#[derive(Debug, Clone, Copy)]
pub struct ViewerPalette {
    pub canvas_bg: Color32,
    pub surface_glass: Color32,
    pub surface_panel: Color32,
    pub surface_hover: Color32,
    pub surface_active: Color32,
    pub border_subtle: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub standby_on: Color32,
    pub standby_on_bg: Color32,
    pub danger: Color32,
    pub danger_hover: Color32,
    pub checker_a: Color32,
    pub checker_b: Color32,
}

fn rgba_hex(v: u32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        ((v >> 24) & 0xFF) as u8,
        ((v >> 16) & 0xFF) as u8,
        ((v >> 8) & 0xFF) as u8,
        (v & 0xFF) as u8,
    )
}

impl ViewerPalette {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                canvas_bg: rgba_hex(0x0D0F14FF),
                surface_glass: rgba_hex(0x161922E0),
                surface_panel: rgba_hex(0x13161EF2),
                surface_hover: rgba_hex(0xFFFFFF18),
                surface_active: rgba_hex(0x38BDF82B),
                border_subtle: rgba_hex(0xFFFFFF1C),
                text_primary: rgba_hex(0xF3F5F9FF),
                text_secondary: rgba_hex(0xA6B0C3FF),
                text_muted: rgba_hex(0x6B7487FF),
                accent: rgba_hex(0x38BDF8FF),
                accent_soft: rgba_hex(0x38BDF824),
                standby_on: rgba_hex(0xFBBF24FF),
                standby_on_bg: rgba_hex(0xFBBF2426),
                danger: rgba_hex(0xF87171FF),
                danger_hover: rgba_hex(0xE11D48EE),
                checker_a: rgba_hex(0x1B1F29FF),
                checker_b: rgba_hex(0x252A37FF),
            },
            ThemeMode::Light => Self {
                canvas_bg: rgba_hex(0xEEF1F6FF),
                surface_glass: rgba_hex(0xFFFFFFE4),
                surface_panel: rgba_hex(0xFAFBFDF4),
                surface_hover: rgba_hex(0x0F172A12),
                surface_active: rgba_hex(0x0284C722),
                border_subtle: rgba_hex(0x0F172A1A),
                text_primary: rgba_hex(0x0F172AFF),
                text_secondary: rgba_hex(0x475569FF),
                text_muted: rgba_hex(0x64748BFF),
                accent: rgba_hex(0x0284C7FF),
                accent_soft: rgba_hex(0x0284C71C),
                standby_on: rgba_hex(0xD97706FF),
                standby_on_bg: rgba_hex(0xF59E0B24),
                danger: rgba_hex(0xDC2626FF),
                danger_hover: rgba_hex(0xE11D48EE),
                checker_a: rgba_hex(0xE2E8F0FF),
                checker_b: rgba_hex(0xF8FAFCFF),
            },
        }
    }

    pub fn clear_color_rgba(&self) -> [f32; 4] {
        [
            self.canvas_bg.r() as f32 / 255.0,
            self.canvas_bg.g() as f32 / 255.0,
            self.canvas_bg.b() as f32 / 255.0,
            1.0,
        ]
    }
}

pub fn apply_egui_theme(ctx: &egui::Context, mode: ThemeMode) {
    let palette = ViewerPalette::for_mode(mode);
    let mut visuals = match mode {
        ThemeMode::Dark => Visuals::dark(),
        ThemeMode::Light => Visuals::light(),
    };
    visuals.panel_fill = palette.canvas_bg;
    visuals.window_fill = palette.surface_panel;
    visuals.window_stroke = Stroke::new(1.0, palette.border_subtle);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.override_text_color = Some(palette.text_primary);
    visuals.selection.bg_fill = palette.accent_soft;
    visuals.selection.stroke = Stroke::new(1.0, palette.accent);

    let mut style = Style {
        visuals,
        ..Default::default()
    };
    style.interaction.tooltip_delay = 0.35;
    let egui_theme = match mode {
        ThemeMode::Dark => egui::Theme::Dark,
        ThemeMode::Light => egui::Theme::Light,
    };
    ctx.set_theme(egui_theme);
    ctx.set_style_of(egui_theme, style);
}
