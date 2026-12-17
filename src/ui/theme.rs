use gpui::{Hsla, Rgba, rgba};

use crate::model::ThemeMode;

#[derive(Debug, Clone, Copy)]
pub struct ViewerPalette {
    pub canvas_bg: Hsla,
    pub surface_glass: Hsla,
    pub surface_panel: Hsla,
    pub surface_hover: Hsla,
    pub surface_active: Hsla,
    pub border_subtle: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_soft: Hsla,
    pub danger: Hsla,
    pub danger_hover: Hsla,
    pub checker_a: Hsla,
    pub checker_b: Hsla,
}

fn hex(v: u32) -> Hsla {
    Rgba::from(rgba(v)).into()
}

impl ViewerPalette {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                canvas_bg: hex(0x0D0F14FF),
                surface_glass: hex(0x161922D8),
                surface_panel: hex(0x13161EEB),
                surface_hover: hex(0xFFFFFF18),
                surface_active: hex(0x38BDF82B),
                border_subtle: hex(0xFFFFFF1A),
                text_primary: hex(0xF3F5F9FF),
                text_secondary: hex(0xA6B0C3FF),
                text_muted: hex(0x6B7487FF),
                accent: hex(0x38BDF8FF),
                accent_soft: hex(0x38BDF824),
                danger: hex(0xF87171FF),
                danger_hover: hex(0xE11D48EE),
                checker_a: hex(0x1B1F29FF),
                checker_b: hex(0x252A37FF),
            },
            ThemeMode::Light => Self {
                canvas_bg: hex(0xEEF1F6FF),
                surface_glass: hex(0xFFFFFFDC),
                surface_panel: hex(0xFAFBFDF0),
                surface_hover: hex(0x0F172A12),
                surface_active: hex(0x0284C722),
                border_subtle: hex(0x0F172A18),
                text_primary: hex(0x0F172AFF),
                text_secondary: hex(0x475569FF),
                text_muted: hex(0x64748BFF),
                accent: hex(0x0284C7FF),
                accent_soft: hex(0x0284C71C),
                danger: hex(0xDC2626FF),
                danger_hover: hex(0xE11D48EE),
                checker_a: hex(0xE2E8F0FF),
                checker_b: hex(0xF8FAFCFF),
            },
        }
    }
}
