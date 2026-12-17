use gpui::prelude::FluentBuilder;
use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, Window,
    WindowControlArea, div, px,
};

use crate::model::ThemeMode;
use crate::ui::ImageViewer;
use crate::ui::theme::ViewerPalette;

pub fn render_titlebar(
    viewer: &ImageViewer,
    palette: &ViewerPalette,
    window: &Window,
    cx: &mut Context<ImageViewer>,
) -> impl IntoElement {
    let is_fullscreen = window.is_fullscreen();
    let is_maximized = window.is_maximized();
    let has_image = viewer.active_image.is_some();

    let title_text = viewer
        .active_image
        .as_ref()
        .map(|img| img.decoded.metadata.file_name.clone())
        .unwrap_or_else(|| "Lumina Image Viewer".to_string());

    let pos_badge = viewer
        .navigator
        .position_display()
        .map(|(cur, total)| format!("{cur} / {total}"));

    let spec_badge = viewer.active_image.as_ref().map(|img| {
        let meta = &img.decoded.metadata;
        let (eff_w, eff_h) = viewer
            .transform
            .effective_dimensions(meta.width, meta.height);
        if meta.is_animated {
            format!(
                "{} × {} · {} · 帧 {}/{}",
                eff_w,
                eff_h,
                meta.format_name,
                viewer.current_frame + 1,
                meta.frame_count
            )
        } else {
            format!("{} × {} · {}", eff_w, eff_h, meta.format_name)
        }
    });

    let theme_icon = match viewer.theme_mode {
        ThemeMode::Dark => "☀",
        ThemeMode::Light => "☾",
    };

    let info_active = viewer.show_info_panel;

    div()
        .id("floating-titlebar")
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(44.0))
        .flex()
        .items_center()
        .justify_between()
        .pl(px(14.0))
        .bg(palette.surface_glass)
        .border_b_1()
        .border_color(palette.border_subtle)
        .on_mouse_move(cx.listener(|this, _, _window, cx| {
            this.mark_chrome_hovered(true, cx);
        }))
        // Left + Center draggable region
        .child(
            div()
                .id("titlebar-drag-area")
                .flex_1()
                .h_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(10.0))
                .window_control_area(WindowControlArea::Drag)
                // Brand emblem
                .child(
                    div()
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(6.0))
                        .bg(palette.accent_soft)
                        .border_1()
                        .border_color(palette.accent)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(palette.accent)
                        .child("◆"),
                )
                // Filename
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(title_text),
                )
                // Index badge
                .when_some(pos_badge, |el, badge| {
                    el.child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(palette.surface_hover)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .text_size(px(11.0))
                            .text_color(palette.text_secondary)
                            .whitespace_nowrap()
                            .child(badge),
                    )
                })
                // Resolution & Format pill
                .when_some(spec_badge, |el, spec| {
                    el.child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(palette.surface_hover)
                            .text_size(px(11.0))
                            .text_color(palette.text_muted)
                            .whitespace_nowrap()
                            .child(spec),
                    )
                }),
        )
        // Right utility buttons + Windows 11 window controls
        .child(
            div()
                .flex()
                .items_center()
                .h_full()
                .gap(px(2.0))
                // Open File button
                .child(titlebar_util_btn(
                    "tb-open",
                    "打开",
                    false,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.open_file_dialog(window, cx);
                    }),
                ))
                // Theme toggle
                .child(titlebar_icon_btn(
                    "tb-theme",
                    theme_icon,
                    false,
                    palette,
                    cx.listener(|this, _, _window, cx| {
                        this.toggle_theme(cx);
                    }),
                ))
                // Info drawer toggle
                .when(has_image, |el| {
                    el.child(titlebar_icon_btn(
                        "tb-info",
                        "ⓘ",
                        info_active,
                        palette,
                        cx.listener(|this, _, _window, cx| {
                            this.toggle_info_panel(cx);
                        }),
                    ))
                })
                // Fullscreen toggle
                .child(titlebar_icon_btn(
                    "tb-fullscreen",
                    if is_fullscreen { "⤢" } else { "⛶" },
                    is_fullscreen,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.toggle_fullscreen(window, cx);
                    }),
                ))
                // Subtle vertical separator before OS window controls
                .child(
                    div()
                        .w(px(1.0))
                        .h(px(16.0))
                        .mx(px(4.0))
                        .bg(palette.border_subtle),
                )
                // Minimize
                .child(
                    div()
                        .id("win-min")
                        .w(px(44.0))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(palette.text_secondary)
                        .hover(|s| s.bg(palette.surface_hover).text_color(palette.text_primary))
                        .window_control_area(WindowControlArea::Min)
                        .when(is_fullscreen, |el| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, window, _| {
                                    window.minimize_window();
                                }),
                            )
                        })
                        .child("─"),
                )
                // Maximize / Restore (native Snap Layouts on Windows 11!)
                .child(
                    div()
                        .id("win-max")
                        .w(px(44.0))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(palette.text_secondary)
                        .hover(|s| s.bg(palette.surface_hover).text_color(palette.text_primary))
                        .window_control_area(WindowControlArea::Max)
                        .when(is_fullscreen, |el| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.toggle_fullscreen(window, cx);
                                }),
                            )
                        })
                        .child(if is_maximized || is_fullscreen {
                            "❐"
                        } else {
                            "☐"
                        }),
                )
                // Close
                .child(
                    div()
                        .id("win-close")
                        .w(px(46.0))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(palette.text_secondary)
                        .hover(|s| s.bg(palette.danger_hover).text_color(gpui::white()))
                        .window_control_area(WindowControlArea::Close)
                        .when(is_fullscreen, |el| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, window, _| {
                                    window.remove_window();
                                }),
                            )
                        })
                        .child("✕"),
                ),
        )
}

fn titlebar_icon_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    palette: &ViewerPalette,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(32.0))
        .h(px(28.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(13.0))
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

fn titlebar_util_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    palette: &ViewerPalette,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(12.0))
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
