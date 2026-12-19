use gpui::prelude::FluentBuilder;
use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, Window, div, px,
};

use crate::model::FitMode;
use crate::ui::ImageViewer;
use crate::ui::theme::ViewerPalette;

pub fn render_prev_nav_arrow(
    palette: &ViewerPalette,
    cx: &mut Context<ImageViewer>,
) -> impl IntoElement {
    div()
        .id("nav-prev-edge")
        .absolute()
        .left(px(18.0))
        .top_1_2()
        .mt(px(-26.0))
        .w(px(44.0))
        .h(px(52.0))
        .rounded(px(14.0))
        .bg(palette.surface_glass)
        .border_1()
        .border_color(palette.border_subtle)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(20.0))
        .text_color(palette.text_primary)
        .hover(|s| s.bg(palette.surface_active).text_color(palette.accent))
        .on_mouse_move(cx.listener(|this, _, _window, cx| {
            this.mark_chrome_hovered(true, cx);
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.prev_image(window, cx);
            }),
        )
        .child("‹")
}

pub fn render_next_nav_arrow(
    viewer: &ImageViewer,
    palette: &ViewerPalette,
    cx: &mut Context<ImageViewer>,
) -> impl IntoElement {
    let right_offset = if viewer.show_info_panel { 340.0 } else { 18.0 };

    div()
        .id("nav-next-edge")
        .absolute()
        .right(px(right_offset))
        .top_1_2()
        .mt(px(-26.0))
        .w(px(44.0))
        .h(px(52.0))
        .rounded(px(14.0))
        .bg(palette.surface_glass)
        .border_1()
        .border_color(palette.border_subtle)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(20.0))
        .text_color(palette.text_primary)
        .hover(|s| s.bg(palette.surface_active).text_color(palette.accent))
        .on_mouse_move(cx.listener(|this, _, _window, cx| {
            this.mark_chrome_hovered(true, cx);
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.next_image(window, cx);
            }),
        )
        .child("›")
}

pub fn render_bottom_dock(
    viewer: &ImageViewer,
    palette: &ViewerPalette,
    cx: &mut Context<ImageViewer>,
) -> impl IntoElement {
    let Some(active) = viewer.active_image.as_ref() else {
        return div().id("dock-hidden");
    };
    let is_animated = active.metadata.is_animated;
    let is_playing = viewer.animation_playing;
    let zoom_label = format!("{}%", viewer.viewport.zoom_percent());
    let is_fit = viewer.viewport.fit_mode == FitMode::FitToWindow;
    let is_actual = viewer.viewport.fit_mode == FitMode::ActualSize;
    let can_nav = viewer.navigator.len() > 1;
    let checker_on = viewer.show_checkerboard;
    let file_actions_enabled = viewer.actionable_displayed_path().is_some();

    div()
        .id("bottom-dock-wrapper")
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(18.0))
        .flex()
        .justify_center()
        .child(
            div()
                .id("bottom-dock-pill")
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(16.0))
                .bg(palette.surface_glass)
                .border_1()
                .border_color(palette.border_subtle)
                .flex()
                .items_center()
                .gap(px(4.0))
                .on_mouse_move(cx.listener(|this, _, _window, cx| {
                    this.mark_chrome_hovered(true, cx);
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                // Navigation
                .when(can_nav, |el| {
                    el.child(dock_btn(
                        "dock-prev",
                        "◀",
                        false,
                        false,
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.prev_image(window, cx);
                        }),
                    ))
                    .child(dock_btn(
                        "dock-next",
                        "▶",
                        false,
                        false,
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.next_image(window, cx);
                        }),
                    ))
                    .child(dock_divider(palette))
                })
                // Zoom Controls
                .child(dock_btn(
                    "dock-zoom-out",
                    "−",
                    false,
                    false,
                    palette,
                    cx.listener(|this, _, _window, cx| {
                        this.zoom_step(false, cx);
                    }),
                ))
                .child(
                    div()
                        .id("dock-zoom-pill")
                        .h(px(32.0))
                        .min_w(px(58.0))
                        .px(px(8.0))
                        .rounded(px(9.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .hover(|s| s.bg(palette.surface_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.toggle_fit_or_actual(window, cx);
                            }),
                        )
                        .child(zoom_label),
                )
                .child(dock_btn(
                    "dock-zoom-in",
                    "+",
                    false,
                    false,
                    palette,
                    cx.listener(|this, _, _window, cx| {
                        this.zoom_step(true, cx);
                    }),
                ))
                .child(dock_text_btn(
                    "dock-fit",
                    "适应",
                    is_fit,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.fit_to_window(window, cx);
                    }),
                ))
                .child(dock_text_btn(
                    "dock-100",
                    "1:1",
                    is_actual,
                    palette,
                    cx.listener(|this, _, _window, cx| {
                        this.set_actual_size(cx);
                    }),
                ))
                .child(dock_divider(palette))
                // Transform Controls
                .child(dock_btn(
                    "dock-rot-ccw",
                    "↺",
                    false,
                    false,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.rotate_ccw(window, cx);
                    }),
                ))
                .child(dock_btn(
                    "dock-rot-cw",
                    "↻",
                    false,
                    false,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.rotate_cw(window, cx);
                    }),
                ))
                .child(dock_btn(
                    "dock-flip-h",
                    "⇄",
                    viewer.desired_transform().flip_h,
                    false,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.flip_horizontal(window, cx);
                    }),
                ))
                .child(dock_btn(
                    "dock-flip-v",
                    "⇅",
                    viewer.desired_transform().flip_v,
                    false,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.flip_vertical(window, cx);
                    }),
                ))
                // Animation Play/Pause (only for animated GIF/WebP)
                .when(is_animated, |el| {
                    el.child(dock_divider(palette)).child(dock_btn(
                        "dock-anim-play",
                        if is_playing { "⏸" } else { "▶" },
                        is_playing,
                        false,
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.toggle_animation(window, cx);
                        }),
                    ))
                })
                .child(dock_divider(palette))
                // Transparency Checkerboard toggle
                .child(dock_btn(
                    "dock-checker",
                    "▦",
                    checker_on,
                    false,
                    palette,
                    cx.listener(|this, _, _window, cx| {
                        this.toggle_checkerboard(cx);
                    }),
                ))
                // Copy Image to Clipboard
                .child(
                    div()
                        .when(!file_actions_enabled, |el| el.opacity(0.45))
                        .child(dock_text_btn(
                            "dock-copy",
                            "复制",
                            false,
                            palette,
                            cx.listener(|this, _, _window, cx| {
                                this.copy_current_image(cx);
                            }),
                        )),
                )
                // Reveal in Explorer
                .child(
                    div()
                        .when(!file_actions_enabled, |el| el.opacity(0.45))
                        .child(dock_text_btn(
                            "dock-explorer",
                            "定位",
                            false,
                            palette,
                            cx.listener(|this, _, _window, cx| {
                                this.reveal_in_explorer(cx);
                            }),
                        )),
                )
                // Delete to Recycle Bin
                .child(
                    div()
                        .when(!file_actions_enabled, |el| el.opacity(0.45))
                        .child(dock_btn(
                            "dock-delete",
                            "🗑",
                            false,
                            true,
                            palette,
                            cx.listener(|this, _, window, cx| {
                                this.delete_current_to_recycle_bin(false, window, cx);
                            }),
                        )),
                ),
        )
}

pub fn render_toast(viewer: &ImageViewer, palette: &ViewerPalette) -> impl IntoElement {
    let Some(msg) = viewer.toast_message.as_ref() else {
        return div().id("toast-empty");
    };

    div()
        .id("toast-wrapper")
        .absolute()
        .top(px(58.0))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(999.0))
                .bg(palette.surface_panel)
                .border_1()
                .border_color(palette.accent)
                .text_size(px(12.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .child(msg.clone()),
        )
}

fn dock_divider(palette: &ViewerPalette) -> impl IntoElement {
    div()
        .w(px(1.0))
        .h(px(18.0))
        .mx(px(4.0))
        .bg(palette.border_subtle)
}

fn dock_btn(
    id: &'static str,
    symbol: &'static str,
    active: bool,
    danger: bool,
    palette: &ViewerPalette,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let hover_bg = if danger {
        palette.danger_hover
    } else {
        palette.surface_hover
    };
    let hover_fg = if danger {
        gpui::white()
    } else {
        palette.text_primary
    };

    div()
        .id(id)
        .w(px(34.0))
        .h(px(32.0))
        .rounded(px(9.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(14.0))
        .bg(if active {
            palette.surface_active
        } else {
            gpui::transparent_black()
        })
        .text_color(if active {
            palette.accent
        } else if danger {
            palette.danger
        } else {
            palette.text_secondary
        })
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, on_click)
        .child(symbol)
}

fn dock_text_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    palette: &ViewerPalette,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(32.0))
        .px(px(10.0))
        .rounded(px(9.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(12.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .bg(if active {
            palette.surface_active
        } else {
            gpui::transparent_black()
        })
        .text_color(if active {
            palette.accent
        } else {
            palette.text_secondary
        })
        .hover(|s| s.bg(palette.surface_hover).text_color(palette.text_primary))
        .on_mouse_down(MouseButton::Left, on_click)
        .child(label)
}
