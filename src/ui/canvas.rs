use gpui::prelude::FluentBuilder;
use gpui::{
    Bounds, Context, Corners, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels,
    Point, Size, Styled, Window, canvas, div, fill, point, px, size,
};

use crate::ui::ImageViewer;
use crate::ui::theme::ViewerPalette;

pub fn render_canvas_layer(
    viewer: &ImageViewer,
    palette: &ViewerPalette,
    cx: &mut Context<ImageViewer>,
) -> impl IntoElement {
    if let Some(error) = viewer.session.load_error.as_ref() {
        return render_error_state(error.clone(), palette, cx).into_any_element();
    }

    if let Some(paint_err) = viewer.session.paint_error() {
        return render_error_state(paint_err.to_string(), palette, cx).into_any_element();
    }

    if viewer.active_image.is_none() {
        if viewer.blank_for_standby {
            return div().size_full().into_any_element();
        }
        if viewer.session.is_loading {
            return render_loading_state(palette).into_any_element();
        }
        return render_welcome_state(palette, cx).into_any_element();
    }

    let active = viewer.active_image.as_ref().unwrap();
    let render_image = viewer
        .active_render
        .clone()
        .unwrap_or_else(|| active.base_render.clone());
    let frame_index = viewer
        .current_frame
        .min(render_image.frame_count().saturating_sub(1));
    let has_alpha = active.metadata.has_alpha;
    let show_checkerboard = viewer.show_checkerboard && has_alpha;
    let (img_w, img_h) = viewer
        .applied_transform()
        .effective_dimensions(active.metadata.width, active.metadata.height);
    let viewport = viewer.viewport;
    let checker_a = palette.checker_a;
    let checker_b = palette.checker_b;
    let border_subtle = palette.border_subtle;
    let info_panel_open = viewer.show_info_panel;
    let paint_already_confirmed = viewer.session.is_paint_confirmed_for(render_image.id);
    let entity_weak = cx.entity().downgrade();
    let entity_weak_paint = entity_weak.clone();

    div()
        .id("image-canvas-container")
        .size_full()
        .relative()
        .overflow_hidden()
        .cursor(if viewer.is_dragging {
            gpui::CursorStyle::ClosedHand
        } else {
            gpui::CursorStyle::OpenHand
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event, window, cx| {
                this.handle_canvas_mouse_down(event, window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Navigate(gpui::NavigationDirection::Back),
            cx.listener(|this, _, window, cx| {
                this.prev_image(window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Navigate(gpui::NavigationDirection::Forward),
            cx.listener(|this, _, window, cx| {
                this.next_image(window, cx);
            }),
        )
        .on_mouse_move(cx.listener(|this, event, _window, cx| {
            this.handle_canvas_mouse_move(event, cx);
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _window, cx| {
                this.handle_canvas_mouse_up(cx);
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, _window, cx| {
                this.handle_canvas_mouse_up(cx);
            }),
        )
        .on_scroll(cx.listener(|this, event, _window, cx| {
            this.handle_canvas_scroll(event, cx);
        }))
        .on_pinch(cx.listener(|this, event, _window, cx| {
            this.handle_canvas_pinch(event, cx);
        }))
        .child(
            canvas(
                move |bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut gpui::App| {
                    let _ = entity_weak.update(cx, |this, _| {
                        this.update_canvas_bounds(bounds);
                    });
                    bounds
                },
                move |bounds: Bounds<Pixels>,
                      _prepaint: Bounds<Pixels>,
                      window: &mut Window,
                      cx: &mut gpui::App| {
                    let view_w = f32::from(bounds.size.width);
                    let view_h = f32::from(bounds.size.height);
                    let right_inset = if info_panel_open { 326.0 } else { 0.0 };
                    let effective_view_w = (view_w - right_inset).max(120.0);

                    let mut vp = viewport;
                    vp.sync_fit_if_needed(img_w as f32, img_h as f32, effective_view_w, view_h);

                    let draw_w = img_w as f32 * vp.zoom;
                    let draw_h = img_h as f32 * vp.zoom;
                    let center_x = f32::from(bounds.origin.x) + effective_view_w * 0.5 + vp.pan_x;
                    let center_y = f32::from(bounds.origin.y) + view_h * 0.5 + vp.pan_y;

                    let image_bounds = Bounds {
                        origin: point(px(center_x - draw_w * 0.5), px(center_y - draw_h * 0.5)),
                        size: size(px(draw_w), px(draw_h)),
                    };

                    let visible = bounds.intersect(&image_bounds);
                    if f32::from(visible.size.width) <= 0.0 || f32::from(visible.size.height) <= 0.0
                    {
                        return;
                    }

                    // Screen-space transparency checkerboard behind alpha-capable images
                    if show_checkerboard {
                        paint_checkerboard(window, visible, checker_a, checker_b);
                    }

                    let render_id = render_image.id;
                    if let Err(err) = window.paint_image(
                        bounds,
                        image_bounds,
                        Corners::default(),
                        render_image,
                        frame_index,
                        false,
                    ) {
                        let entity_for_err = entity_weak_paint.clone();
                        let msg = format!("GPU 纹理绘制失败（可能超出显存或纹理尺寸上限）：{err}");
                        window.defer(cx, move |_window, cx| {
                            let _ = entity_for_err.update(cx, |this, cx| {
                                this.report_paint_error_once(render_id, msg, cx);
                            });
                        });
                        return;
                    }

                    if !paint_already_confirmed {
                        let entity_for_ok = entity_weak_paint.clone();
                        window.defer(cx, move |_window, cx| {
                            let _ = entity_for_ok.update(cx, |this, cx| {
                                this.mark_paint_succeeded(render_id, cx);
                            });
                        });
                    }

                    // Subtle hairline border framing the image
                    window.paint_quad(gpui::PaintQuad {
                        bounds: visible,
                        corner_radii: Corners::default(),
                        background: gpui::transparent_black().into(),
                        border_widths: gpui::Edges::all(px(1.0)),
                        border_color: border_subtle,
                        border_style: gpui::BorderStyle::Solid,
                    });
                },
            )
            .size_full(),
        )
        .when(
            viewer.show_loading_badge || viewer.transform_tracker.is_transforming,
            |el| {
                let status_text = if viewer.show_loading_badge {
                    "正在加载下一张..."
                } else {
                    "正在旋转/翻转..."
                };
                el.child(
                    div()
                        .absolute()
                        .top(px(58.0))
                        .left(px(18.0))
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(999.0))
                        .bg(palette.surface_panel)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .text_size(px(11.0))
                        .text_color(palette.text_secondary)
                        .child(status_text),
                )
            },
        )
        .into_any_element()
}

fn paint_checkerboard(
    window: &mut Window,
    rect: Bounds<Pixels>,
    color_a: gpui::Hsla,
    color_b: gpui::Hsla,
) {
    // Paint solid base first, then alternating tiles (cuts quad count in half!)
    window.paint_quad(fill(rect, color_a));

    let x0 = f32::from(rect.origin.x);
    let y0 = f32::from(rect.origin.y);
    let w = f32::from(rect.size.width);
    let h = f32::from(rect.size.height);

    // Pick a comfortable tile size and ensure quad count remains modest even on 4K displays
    let mut tile = 16.0_f32;
    while ((w / tile) * (h / tile) * 0.5) > 2200.0 {
        tile *= 1.5;
    }

    let cols = (w / tile).ceil() as i32;
    let rows = (h / tile).ceil() as i32;

    for r in 0..rows {
        let ty = y0 + r as f32 * tile;
        let th = (y0 + h - ty).min(tile);
        if th <= 0.0 {
            continue;
        }
        let start_col = if r % 2 == 0 { 0 } else { 1 };
        let mut c = start_col;
        while c < cols {
            let tx = x0 + c as f32 * tile;
            let tw = (x0 + w - tx).min(tile);
            if tw > 0.0 {
                let tile_bounds = Bounds {
                    origin: Point::new(px(tx), px(ty)),
                    size: Size::new(px(tw), px(th)),
                };
                window.paint_quad(fill(tile_bounds, color_b));
            }
            c += 2;
        }
    }
}

fn render_welcome_state(
    palette: &ViewerPalette,
    cx: &mut Context<ImageViewer>,
) -> impl IntoElement {
    div()
        .id("welcome-screen")
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p(px(32.0))
        .child(
            div()
                .w(px(520.0))
                .p(px(32.0))
                .rounded(px(20.0))
                .bg(palette.surface_glass)
                .border_1()
                .border_color(palette.border_subtle)
                .flex()
                .flex_col()
                .items_center()
                .gap(px(18.0))
                // App Emblem
                .child(
                    div()
                        .w(px(64.0))
                        .h(px(64.0))
                        .rounded(px(18.0))
                        .bg(palette.accent_soft)
                        .border_1()
                        .border_color(palette.accent)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(28.0))
                        .text_color(palette.accent)
                        .child("◆"),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("Lumina Image Viewer"),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(palette.text_secondary)
                                .child("将图片或文件夹拖拽到窗口中，或点击下方按钮快速浏览"),
                        ),
                )
                // Primary action buttons
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .pt(px(4.0))
                        .child(
                            div()
                                .id("welcome-open-file")
                                .px(px(18.0))
                                .py(px(10.0))
                                .rounded(px(10.0))
                                .bg(palette.accent)
                                .cursor_pointer()
                                .text_size(px(13.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(gpui::rgb(0x0B1120))
                                .hover(|s| s.opacity(0.9))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.open_file_dialog(window, cx);
                                    }),
                                )
                                .child("打开图片 (Ctrl+O)"),
                        )
                        .child(
                            div()
                                .id("welcome-open-folder")
                                .px(px(18.0))
                                .py(px(10.0))
                                .rounded(px(10.0))
                                .bg(palette.surface_hover)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .cursor_pointer()
                                .text_size(px(13.0))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .hover(|s| s.bg(palette.surface_active).text_color(palette.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.open_folder_dialog(window, cx);
                                    }),
                                )
                                .child("打开文件夹"),
                        ),
                )
                // Supported formats & shortcuts summary
                .child(
                    div()
                        .w_full()
                        .mt(px(6.0))
                        .p(px(14.0))
                        .rounded(px(12.0))
                        .bg(palette.surface_hover)
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.text_muted)
                                .child("支持格式：PNG · JPG · WebP(含动图) · GIF(动图) · SVG · BMP · ICO · TIFF · TGA · QOI · EXR"),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(palette.text_secondary)
                                .child("←/→ 翻页 · 滚轮缩放 · 拖拽平移 · R 旋转 · H/V 翻转 · I 信息面板 · F11 全屏 · Delete 移至回收站"),
                        ),
                )
                .child(
                    div()
                        .id("welcome-default-apps")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(palette.accent)
                        .hover(|s| s.bg(palette.accent_soft))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _window, cx| {
                                this.open_default_apps(cx);
                            }),
                        )
                        .child("打开 Windows 默认应用设置 →"),
                ),
        )
}

fn render_loading_state(palette: &ViewerPalette) -> impl IntoElement {
    div()
        .id("loading-screen")
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .px(px(20.0))
                .py(px(12.0))
                .rounded(px(12.0))
                .bg(palette.surface_glass)
                .border_1()
                .border_color(palette.border_subtle)
                .text_size(px(13.0))
                .text_color(palette.text_secondary)
                .child("正在解码图片..."),
        )
}

fn render_error_state(
    error: String,
    palette: &ViewerPalette,
    cx: &mut Context<ImageViewer>,
) -> impl IntoElement {
    div()
        .id("error-screen")
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .child(
            div()
                .w(px(440.0))
                .p(px(24.0))
                .rounded(px(16.0))
                .bg(palette.surface_glass)
                .border_1()
                .border_color(palette.danger)
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.danger)
                        .child("无法显示此图片"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(palette.text_secondary)
                        .child(error),
                )
                .child(
                    div()
                        .id("error-open-other")
                        .mt(px(4.0))
                        .px(px(16.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(palette.surface_hover)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(palette.text_primary)
                        .hover(|s| s.bg(palette.surface_active).text_color(palette.accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.open_file_dialog(window, cx);
                            }),
                        )
                        .child("选择其他图片"),
                ),
        )
}
