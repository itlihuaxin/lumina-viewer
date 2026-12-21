use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, PointerButton, Rect, RichText, Sense,
    Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

use crate::ui::LuminaApp;
use crate::ui::theme::ViewerPalette;

pub fn render_canvas_layer(app: &mut LuminaApp, ui: &mut Ui, palette: &ViewerPalette) {
    let rect = ui.max_rect();
    let ppp = ui.ctx().pixels_per_point().max(0.5);
    app.update_canvas_rect_and_dpi(rect, ppp);

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, palette.canvas_bg);

    if app.blank_for_standby {
        return;
    }

    if let Some(error) = app.session.load_error.clone() {
        render_error_state(app, ui, rect, &error, palette);
        return;
    }

    if let Some(paint_err) = app.session.paint_error().map(str::to_string) {
        render_error_state(app, ui, rect, &paint_err, palette);
        return;
    }

    if app.active_image.is_none() {
        if app.session.is_loading {
            render_loading_state(ui, rect, palette);
        } else {
            render_welcome_state(app, ui, rect, palette);
        }
        return;
    }

    // Reserve full-canvas interaction area for pan, wheel zoom, double-click, and back/forward mouse buttons.
    let response = ui.allocate_rect(rect, Sense::click_and_drag());

    // Handle pointer interactions on canvas (only when not hovering floating menus)
    if response.drag_started_by(PointerButton::Primary) {
        app.cancel_zoom_animation();
        app.is_dragging = true;
    }
    if response.dragged_by(PointerButton::Primary) {
        let delta = response.drag_delta();
        if delta.length_sq() > 0.0 {
            app.cancel_zoom_animation();
            app.viewport.pan_by(delta.x, delta.y);
            app.bump_chrome_activity();
        }
    }
    if response.drag_stopped_by(PointerButton::Primary) || !ui.input(|i| i.pointer.primary_down()) {
        app.is_dragging = false;
    }
    if response.double_clicked_by(PointerButton::Primary) {
        app.toggle_fit_actual();
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(if app.is_dragging {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Grab
        });

        let (scroll_y, pinch_zoom, ctrl_held, pointer_pos) = ui.input(|i| {
            let sy = i.smooth_scroll_delta.y;
            let zoom_delta = i.zoom_delta();
            let ctrl = i.modifiers.ctrl || i.modifiers.command;
            let pos = i.pointer.hover_pos();
            (sy, zoom_delta, ctrl, pos)
        });

        if (pinch_zoom - 1.0).abs() > 0.001 {
            // Trackpad pinch is already continuous per-frame -> apply 1:1 immediately
            app.zoom_around_screen_pos_immediate(pinch_zoom, pointer_pos.unwrap_or(rect.center()));
        } else if scroll_y.abs() > 0.01 {
            if app.viewport.fit_mode == crate::model::FitMode::FitWidth && !ctrl_held {
                // In long-screenshot FitWidth mode, plain mouse wheel scrolls vertically;
                // Ctrl + wheel zooms around cursor cleanly (UX-01).
                app.scroll_fit_width(scroll_y);
            } else {
                let factor = (1.0 + scroll_y * 0.0016).clamp(0.75, 1.35);
                app.zoom_around_screen_pos(factor, pointer_pos.unwrap_or(rect.center()));
            }
        }

        // Mouse side buttons (Back / Forward) switch previous / next image
        let (nav_back, nav_fwd) = ui.input(|i| {
            (
                i.pointer.button_pressed(PointerButton::Extra1),
                i.pointer.button_pressed(PointerButton::Extra2),
            )
        });
        if nav_back {
            app.prev_image(ui.ctx());
        } else if nav_fwd {
            app.next_image(ui.ctx());
        }
    }

    // Resolve current frame texture (validating GPU max_texture_side and recording paint health).
    // Always reuses the underlying base_render texture across all rotations & flips (PERF-02!).
    let Some((paint_key, tex_id, has_alpha, img_w, img_h, transform)) =
        app.ensure_active_frame_texture(ui.ctx())
    else {
        // ensure_active_frame_texture already recorded paint_error if GPU upload failed
        if let Some(paint_err) = app.session.paint_error().map(str::to_string) {
            render_error_state(app, ui, rect, &paint_err, palette);
        }
        return;
    };

    let right_inset = if app.show_info_panel { 326.0 } else { 0.0 };
    let effective_view_w = (rect.width() - right_inset).max(120.0);
    let view_h = rect.height().max(120.0);

    let mut vp = app.viewport;
    vp.sync_fit_if_needed_dpi(img_w as f32, img_h as f32, effective_view_w, view_h, ppp);
    app.viewport.min_zoom = vp.min_zoom;
    if matches!(
        app.viewport.fit_mode,
        crate::model::FitMode::FitToWindow | crate::model::FitMode::FitWidth
    ) {
        app.viewport.zoom = vp.zoom;
        app.viewport.pan_x = vp.pan_x;
        app.viewport.pan_y = vp.pan_y;
    }

    let (draw_w, draw_h) = vp.draw_size_logical(img_w as f32, img_h as f32, ppp);
    let center_x = rect.left() + effective_view_w * 0.5 + vp.pan_x;
    let center_y = rect.top() + view_h * 0.5 + vp.pan_y;
    let (min_x, min_y) = crate::model::ViewportState::aligned_image_min_logical(
        center_x, center_y, draw_w, draw_h, ppp,
    );

    let image_rect = Rect::from_min_size(pos2(min_x, min_y), vec2(draw_w, draw_h));
    let visible = rect.intersect(image_rect);

    if visible.width() > 0.0 && visible.height() > 0.0 {
        if app.show_checkerboard && has_alpha {
            paint_checkerboard(&painter, visible, palette.checker_a, palette.checker_b);
        }

        // GPU-only rotation & flip via 4-vertex Mesh with inverse-transformed UVs (0 pixel copy!)
        let uvs = transform.uv_corners();
        let corners = [
            image_rect.left_top(),
            image_rect.right_top(),
            image_rect.right_bottom(),
            image_rect.left_bottom(),
        ];
        let mut mesh = egui::Mesh::with_texture(tex_id);
        mesh.vertices.reserve(4);
        for i in 0..4 {
            mesh.vertices.push(egui::epaint::Vertex {
                pos: corners[i],
                uv: pos2(uvs[i].0, uvs[i].1),
                color: Color32::WHITE,
            });
        }
        mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        painter.add(egui::Shape::mesh(mesh));

        painter.rect_stroke(
            visible,
            0.0,
            Stroke::new(1.0, palette.border_subtle),
            StrokeKind::Inside,
        );

        // Confirm CPU-side texture upload + draw command submission for this exact PaintFrameKey
        // (render_id + load_generation + frame_index + transform_version).
        if !app.session.is_paint_confirmed_for_frame(paint_key) {
            app.session.mark_paint_succeeded_frame(paint_key);
        }
        app.mark_active_draw_submitted();
    }

    // Subtle status pill when loading >120ms or transforming in background
    if app.show_loading_badge || app.transform_tracker.is_transforming {
        let status_text = if app.show_loading_badge {
            "正在加载下一张..."
        } else {
            "正在旋转/翻转..."
        };
        let badge_pos = pos2(rect.left() + 18.0, rect.top() + 58.0);
        let galley = painter.layout_no_wrap(
            status_text.to_string(),
            FontId::proportional(11.5),
            palette.text_secondary,
        );
        let badge_rect = Rect::from_min_size(badge_pos, galley.size() + vec2(22.0, 12.0));
        painter.rect_filled(badge_rect, CornerRadius::same(14), palette.surface_panel);
        painter.rect_stroke(
            badge_rect,
            CornerRadius::same(14),
            Stroke::new(1.0, palette.border_subtle),
            StrokeKind::Inside,
        );
        painter.galley(
            badge_rect.min + vec2(11.0, 6.0),
            galley,
            palette.text_secondary,
        );
    }
}

fn paint_checkerboard(painter: &egui::Painter, rect: Rect, color_a: Color32, color_b: Color32) {
    painter.rect_filled(rect, 0.0, color_a);

    let w = rect.width();
    let h = rect.height();
    let mut tile = 16.0_f32;
    while ((w / tile) * (h / tile) * 0.5) > 1800.0 {
        tile *= 1.5;
    }

    let cols = (w / tile).ceil() as i32;
    let rows = (h / tile).ceil() as i32;
    for r in 0..rows {
        let ty = rect.top() + r as f32 * tile;
        let th = (rect.bottom() - ty).min(tile);
        if th <= 0.0 {
            continue;
        }
        let mut c = if r % 2 == 0 { 0 } else { 1 };
        while c < cols {
            let tx = rect.left() + c as f32 * tile;
            let tw = (rect.right() - tx).min(tile);
            if tw > 0.0 {
                painter.rect_filled(
                    Rect::from_min_size(pos2(tx, ty), vec2(tw, th)),
                    0.0,
                    color_b,
                );
            }
            c += 2;
        }
    }
}

fn render_loading_state(ui: &mut Ui, rect: Rect, palette: &ViewerPalette) {
    let painter = ui.painter_at(rect);
    let center = rect.center();
    let box_rect = Rect::from_center_size(center, vec2(170.0, 44.0));
    painter.rect_filled(box_rect, CornerRadius::same(12), palette.surface_panel);
    painter.rect_stroke(
        box_rect,
        CornerRadius::same(12),
        Stroke::new(1.0, palette.border_subtle),
        StrokeKind::Inside,
    );
    painter.text(
        center,
        Align2::CENTER_CENTER,
        "正在加载图片...",
        FontId::proportional(13.0),
        palette.text_secondary,
    );
}

fn render_error_state(
    app: &mut LuminaApp,
    ui: &mut Ui,
    rect: Rect,
    error: &str,
    palette: &ViewerPalette,
) {
    let card_size = vec2(440.0, 196.0);
    let card_rect = Rect::from_center_size(rect.center(), card_size);
    let painter = ui.painter_at(rect);
    painter.rect_filled(card_rect, CornerRadius::same(16), palette.surface_panel);
    painter.rect_stroke(
        card_rect,
        CornerRadius::same(16),
        Stroke::new(1.0, palette.border_subtle),
        StrokeKind::Inside,
    );

    let inner = card_rect.shrink(24.0);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::top_down(Align::Center)),
    );
    child.add_space(6.0);
    child.label(
        RichText::new("无法打开此图片")
            .size(16.0)
            .strong()
            .color(palette.danger),
    );
    child.add_space(8.0);
    child.label(
        RichText::new(error)
            .size(12.5)
            .color(palette.text_secondary),
    );
    child.add_space(18.0);
    if styled_pill_button(&mut child, "选择其他图片", true, palette).clicked() {
        app.open_file_dialog(ui.ctx());
    }
}

fn render_welcome_state(app: &mut LuminaApp, ui: &mut Ui, rect: Rect, palette: &ViewerPalette) {
    let card_size = vec2(500.0, 310.0);
    let card_rect = Rect::from_center_size(rect.center(), card_size);
    let painter = ui.painter_at(rect);
    painter.rect_filled(card_rect, CornerRadius::same(20), palette.surface_panel);
    painter.rect_stroke(
        card_rect,
        CornerRadius::same(20),
        Stroke::new(1.0, palette.border_subtle),
        StrokeKind::Inside,
    );

    let inner = card_rect.shrink(28.0);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::top_down(Align::Center)),
    );

    // Subtle glowing diamond badge
    let (badge_rect, _) = child.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
    child
        .painter()
        .rect_filled(badge_rect, CornerRadius::same(14), palette.accent_soft);
    child.painter().rect_stroke(
        badge_rect,
        CornerRadius::same(14),
        Stroke::new(1.0, palette.accent),
        StrokeKind::Inside,
    );
    child.painter().text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        "◆",
        FontId::proportional(22.0),
        palette.accent,
    );

    child.add_space(14.0);
    child.label(
        RichText::new("Lumina Image Viewer")
            .size(21.0)
            .strong()
            .color(palette.text_primary),
    );
    child.add_space(6.0);
    child.label(
        RichText::new("Rust + egui 极速硬件加速看图器 · 拖拽任意图片或文件夹到此窗口")
            .size(12.5)
            .color(palette.text_secondary),
    );
    child.add_space(20.0);

    child.horizontal(|ui| {
        ui.add_space(68.0);
        if styled_pill_button(ui, "打开图片 (Ctrl+O)", true, palette).clicked() {
            app.open_file_dialog(ui.ctx());
        }
        ui.add_space(10.0);
        if styled_pill_button(ui, "打开文件夹", false, palette).clicked() {
            app.open_folder_dialog(ui.ctx());
        }
    });

    child.add_space(20.0);
    child.label(
        RichText::new(
            "支持 PNG · JPG · WebP(动图) · GIF · SVG · BMP · ICO · TIFF · TGA · QOI · HDR · EXR",
        )
        .size(11.0)
        .color(palette.text_muted),
    );
    child.add_space(6.0);
    child.label(
        RichText::new("←/→ 切换  ·  滚轮缩放  ·  R 旋转  ·  S 排序分组  ·  I 信息  ·  F11 全屏")
            .size(11.0)
            .color(palette.text_muted),
    );
}

fn styled_pill_button(
    ui: &mut Ui,
    label: &str,
    primary: bool,
    palette: &ViewerPalette,
) -> egui::Response {
    let desired = Vec2::new(if primary { 156.0 } else { 120.0 }, 36.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let bg = if primary {
        if resp.hovered() {
            palette.accent
        } else {
            palette.accent_soft
        }
    } else if resp.hovered() {
        palette.surface_hover
    } else {
        Color32::TRANSPARENT
    };
    let text_col = if primary && resp.hovered() {
        Color32::from_rgb(10, 14, 20)
    } else if primary {
        palette.accent
    } else {
        palette.text_primary
    };
    let border = if primary {
        palette.accent
    } else {
        palette.border_subtle
    };
    ui.painter().rect_filled(rect, CornerRadius::same(10), bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(13.0),
        text_col,
    );
    resp
}
