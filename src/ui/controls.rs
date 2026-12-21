use egui::{
    Align2, Area, Color32, CornerRadius, FontId, Id, Order, Rect, Sense, Stroke, StrokeKind, Ui,
    Vec2, pos2, vec2,
};

use crate::model::FitMode;
use crate::ui::LuminaApp;
use crate::ui::theme::ViewerPalette;

/// Renders vertically centered translucent left/right edge navigation arrows (`‹` / `›`).
pub fn render_side_nav_arrows(app: &mut LuminaApp, ctx: &egui::Context, palette: &ViewerPalette) {
    if app.navigator.len() <= 1 || app.active_image.is_none() {
        return;
    }
    let screen = ctx.content_rect();
    let center_y = screen.center().y;
    let right_offset = if app.show_info_panel { 340.0 } else { 18.0 };

    // Left arrow: dead-center vertically on left edge
    let left_rect = Rect::from_min_size(
        pos2(screen.left() + 18.0, center_y - 26.0),
        vec2(44.0, 52.0),
    );
    Area::new(Id::unique("nav-prev-edge"))
        .order(Order::Foreground)
        .fixed_pos(left_rect.min)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(vec2(44.0, 52.0), Sense::click());
            if resp.hovered() {
                app.chrome_hovered = true;
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let bg = if resp.hovered() {
                palette.surface_active
            } else {
                palette.surface_glass
            };
            let fg = if resp.hovered() {
                palette.accent
            } else {
                palette.text_primary
            };
            ui.painter().rect_filled(rect, CornerRadius::same(14), bg);
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(14),
                Stroke::new(1.0, palette.border_subtle),
                StrokeKind::Inside,
            );
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                "‹",
                FontId::proportional(22.0),
                fg,
            );
            if resp.clicked() {
                app.prev_image(ctx);
            }
        });

    // Right arrow: dead-center vertically on right edge (shifts cleanly left of info drawer)
    let right_rect = Rect::from_min_size(
        pos2(screen.right() - right_offset - 44.0, center_y - 26.0),
        vec2(44.0, 52.0),
    );
    Area::new(Id::unique("nav-next-edge"))
        .order(Order::Foreground)
        .fixed_pos(right_rect.min)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(vec2(44.0, 52.0), Sense::click());
            if resp.hovered() {
                app.chrome_hovered = true;
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let bg = if resp.hovered() {
                palette.surface_active
            } else {
                palette.surface_glass
            };
            let fg = if resp.hovered() {
                palette.accent
            } else {
                palette.text_primary
            };
            ui.painter().rect_filled(rect, CornerRadius::same(14), bg);
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(14),
                Stroke::new(1.0, palette.border_subtle),
                StrokeKind::Inside,
            );
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                "›",
                FontId::proportional(22.0),
                fg,
            );
            if resp.clicked() {
                app.next_image(ctx);
            }
        });
}

/// Renders the floating translucent bottom control dock pill.
pub fn render_bottom_dock(app: &mut LuminaApp, ctx: &egui::Context, palette: &ViewerPalette) {
    let Some(active) = app.active_image.as_ref() else {
        return;
    };
    let is_animated = active.metadata.is_animated;
    let is_playing = app.animation_playing;
    let zoom_label = app.viewport.zoom_percent_label();
    let is_fit = app.viewport.fit_mode == FitMode::FitToWindow;
    let is_fit_width = app.viewport.fit_mode == FitMode::FitWidth;
    let is_actual = app.viewport.fit_mode == FitMode::ActualSize;
    let (eff_w, eff_h) = app
        .applied_transform()
        .effective_dimensions(active.metadata.width, active.metadata.height);
    let is_long_image = crate::model::ViewportState::is_long_vertical_image(eff_w, eff_h);
    let can_nav = app.navigator.len() > 1;
    let checker_on = app.show_checkerboard;
    let file_actions_enabled = app.actionable_displayed_path().is_some();

    let screen = ctx.content_rect();
    let right_inset = if app.show_info_panel { 326.0 } else { 0.0 };
    let center_x = screen.left() + (screen.width() - right_inset) * 0.5;
    let dock_bottom_y = screen.bottom() - 18.0;

    Area::new(Id::unique("bottom-dock-area"))
        .order(Order::Foreground)
        .anchor(
            Align2::CENTER_BOTTOM,
            vec2(center_x - screen.center().x, -18.0),
        )
        .show(ctx, |ui| {
            let _ = dock_bottom_y;
            let frame = egui::Frame::new()
                .fill(palette.surface_glass)
                .stroke(Stroke::new(1.0, palette.border_subtle))
                .corner_radius(CornerRadius::same(16))
                .inner_margin(egui::Margin::symmetric(10, 6));

            let frame_resp = frame.show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
                ui.horizontal(|ui| {
                    if can_nav {
                        if dock_icon_btn(ui, "◀", false, false, true, "上一张 (←)", palette)
                            .clicked()
                        {
                            app.prev_image(ctx);
                        }
                        if dock_icon_btn(ui, "▶", false, false, true, "下一张 (→)", palette)
                            .clicked()
                        {
                            app.next_image(ctx);
                        }
                        dock_divider(ui, palette);
                    }

                    if dock_icon_btn(ui, "−", false, false, true, "缩小 (-)", palette).clicked()
                    {
                        app.zoom_step(false);
                    }
                    let (zrect, _) = ui.allocate_exact_size(vec2(50.0, 30.0), Sense::hover());
                    ui.painter().text(
                        zrect.center(),
                        Align2::CENTER_CENTER,
                        &zoom_label,
                        FontId::proportional(12.0),
                        palette.text_primary,
                    );
                    if dock_icon_btn(ui, "+", false, false, true, "放大 (+)", palette).clicked() {
                        app.zoom_step(true);
                    }
                    if dock_text_btn(ui, "适应", is_fit, true, "适应窗口 (0 / F)", palette)
                        .clicked()
                    {
                        app.fit_to_window();
                    }
                    if is_long_image || is_fit_width {
                        if dock_text_btn(
                            ui,
                            "适宽",
                            is_fit_width,
                            true,
                            "长图适应宽度并滚轮上下滚动 (W)",
                            palette,
                        )
                        .clicked()
                        {
                            app.fit_to_width();
                        }
                    }
                    if dock_text_btn(
                        ui,
                        "1:1",
                        is_actual,
                        true,
                        "原始物理像素尺寸 100% (1)",
                        palette,
                    )
                    .clicked()
                    {
                        app.set_actual_size();
                    }

                    dock_divider(ui, palette);

                    if dock_icon_btn(
                        ui,
                        "↺",
                        false,
                        false,
                        true,
                        "逆时针旋转 90° (Shift+R)",
                        palette,
                    )
                    .clicked()
                    {
                        app.rotate_ccw(ctx);
                    }
                    if dock_icon_btn(ui, "↻", false, false, true, "顺时针旋转 90° (R)", palette)
                        .clicked()
                    {
                        app.rotate_cw(ctx);
                    }
                    if dock_icon_btn(
                        ui,
                        "⇄",
                        app.desired_transform().flip_h,
                        false,
                        true,
                        "水平翻转 (H)",
                        palette,
                    )
                    .clicked()
                    {
                        app.flip_horizontal(ctx);
                    }
                    if dock_icon_btn(
                        ui,
                        "⇅",
                        app.desired_transform().flip_v,
                        false,
                        true,
                        "垂直翻转 (V)",
                        palette,
                    )
                    .clicked()
                    {
                        app.flip_vertical(ctx);
                    }

                    if is_animated {
                        dock_divider(ui, palette);
                        if dock_icon_btn(
                            ui,
                            if is_playing { "⏸" } else { "▶" },
                            is_playing,
                            false,
                            true,
                            "播放/暂停动图 (Space)",
                            palette,
                        )
                        .clicked()
                        {
                            app.toggle_animation(ui.ctx());
                        }
                    }

                    dock_divider(ui, palette);

                    if dock_icon_btn(ui, "▦", checker_on, false, true, "透明棋盘格 (T)", palette)
                        .clicked()
                    {
                        app.toggle_checkerboard();
                    }
                    if dock_text_btn(
                        ui,
                        "复制",
                        false,
                        file_actions_enabled,
                        "复制图片到剪贴板 (Ctrl+C)",
                        palette,
                    )
                    .clicked()
                    {
                        app.copy_current_image();
                    }
                    if dock_text_btn(
                        ui,
                        "定位",
                        false,
                        file_actions_enabled,
                        "在资源管理器中定位 (Ctrl+E)",
                        palette,
                    )
                    .clicked()
                    {
                        app.reveal_in_explorer();
                    }
                    if dock_icon_btn(
                        ui,
                        "🗑",
                        false,
                        true,
                        file_actions_enabled,
                        "移至回收站 (Delete)",
                        palette,
                    )
                    .clicked()
                    {
                        app.delete_current_to_recycle_bin(false, ctx);
                    }
                });
            });

            if frame_resp.response.hovered() {
                app.chrome_hovered = true;
            }
        });
}

pub fn render_toast(app: &LuminaApp, ctx: &egui::Context, palette: &ViewerPalette) {
    let Some(msg) = app.toast_message.as_deref() else {
        return;
    };
    Area::new(Id::unique("toast-overlay"))
        .order(Order::Tooltip)
        .anchor(Align2::CENTER_TOP, vec2(0.0, 56.0))
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(palette.surface_panel)
                .stroke(Stroke::new(1.0, palette.accent))
                .corner_radius(CornerRadius::same(18))
                .inner_margin(egui::Margin::symmetric(14, 7))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(msg)
                            .size(12.0)
                            .color(palette.text_primary),
                    );
                });
        });
}

fn dock_divider(ui: &mut Ui, palette: &ViewerPalette) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, 30.0), Sense::hover());
    let x = rect.center().x;
    ui.painter().line_segment(
        [pos2(x, rect.top() + 6.0), pos2(x, rect.bottom() - 6.0)],
        Stroke::new(1.0, palette.border_subtle),
    );
}

fn dock_icon_btn(
    ui: &mut Ui,
    symbol: &str,
    active: bool,
    danger: bool,
    enabled: bool,
    tooltip: &str,
    palette: &ViewerPalette,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(32.0, 30.0), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let bg = if !enabled {
        Color32::TRANSPARENT
    } else if active {
        palette.surface_active
    } else if resp.hovered() {
        if danger {
            palette.danger_hover
        } else {
            palette.surface_hover
        }
    } else {
        Color32::TRANSPARENT
    };
    let fg = if !enabled {
        palette.text_muted
    } else if active {
        palette.accent
    } else if danger && resp.hovered() {
        Color32::WHITE
    } else if danger {
        palette.danger
    } else {
        palette.text_primary
    };
    ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        symbol,
        FontId::proportional(14.0),
        fg,
    );
    resp.on_hover_text(tooltip)
}

fn dock_text_btn(
    ui: &mut Ui,
    text: &str,
    active: bool,
    enabled: bool,
    tooltip: &str,
    palette: &ViewerPalette,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let width = (text.chars().count() as f32 * 13.0 + 18.0).max(40.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 30.0), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let bg = if !enabled {
        Color32::TRANSPARENT
    } else if active {
        palette.surface_active
    } else if resp.hovered() {
        palette.surface_hover
    } else {
        Color32::TRANSPARENT
    };
    let fg = if !enabled {
        palette.text_muted
    } else if active {
        palette.accent
    } else {
        palette.text_primary
    };
    ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(12.0),
        fg,
    );
    resp.on_hover_text(tooltip)
}
