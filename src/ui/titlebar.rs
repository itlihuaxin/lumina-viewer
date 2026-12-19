use gpui::prelude::FluentBuilder;
use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, Window,
    WindowControlArea, div, px,
};

use crate::folder::{SortDirection, SortField};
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
        .map(|img| img.metadata.file_name.clone())
        .unwrap_or_else(|| "Lumina Image Viewer".to_string());

    let pos_badge = viewer
        .navigator
        .position_display()
        .map(|(cur, total)| format!("{cur} / {total}"));

    let spec_badge = viewer.active_image.as_ref().map(|img| {
        let meta = &img.metadata;
        let (eff_w, eff_h) = viewer
            .desired_transform()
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
    let sort_active = viewer.show_sort_menu;
    let sort_label = format!(
        "↑↓ {}",
        viewer
            .navigator
            .sort_options
            .short_label(viewer.navigator.synced_from_explorer)
    );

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
                // Sort & Group selector button
                .when(has_image, |el| {
                    el.child(
                        div()
                            .id("tb-sort")
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .whitespace_nowrap()
                            .bg(if sort_active {
                                palette.surface_active
                            } else {
                                gpui::transparent_black()
                            })
                            .text_color(if sort_active {
                                palette.accent
                            } else {
                                palette.text_secondary
                            })
                            .hover(|s| s.bg(palette.surface_hover).text_color(palette.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _window, cx| {
                                    cx.stop_propagation();
                                    this.toggle_sort_menu(cx);
                                }),
                            )
                            .child(sort_label),
                    )
                })
                // Fast Standby toggle (hide to tray for instant warm wake)
                .child(titlebar_icon_btn(
                    "tb-standby",
                    "⚡",
                    viewer.fast_standby,
                    palette,
                    cx.listener(|this, _, _window, cx| {
                        this.toggle_fast_standby(cx);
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
                                cx.listener(|this, _, window, cx| {
                                    this.request_close_or_hide(window, cx);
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

pub fn render_sort_menu(
    viewer: &ImageViewer,
    palette: &ViewerPalette,
    cx: &mut Context<ImageViewer>,
) -> impl IntoElement {
    let opts = viewer.navigator.sort_options;
    let synced = viewer.navigator.synced_from_explorer;

    div()
        .id("sort-popover")
        .absolute()
        .top(px(50.0))
        .right(px(164.0))
        .w(px(236.0))
        .p(px(10.0))
        .rounded(px(12.0))
        .bg(palette.surface_panel)
        .border_1()
        .border_color(palette.border_subtle)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .on_mouse_move(cx.listener(|this, _, _window, cx| {
            this.mark_chrome_hovered(true, cx);
        }))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(sort_section_header("排序方式", palette))
        .child(sort_menu_item(
            "sort-field-name",
            "名称",
            opts.field == SortField::Name && !synced,
            palette,
            cx.listener(|this, _, window, cx| {
                this.set_sort_field(SortField::Name, window, cx);
            }),
        ))
        .child(sort_menu_item(
            "sort-field-modified",
            "修改日期",
            opts.field == SortField::Modified && !synced,
            palette,
            cx.listener(|this, _, window, cx| {
                this.set_sort_field(SortField::Modified, window, cx);
            }),
        ))
        .child(sort_menu_item(
            "sort-field-created",
            "创建日期",
            opts.field == SortField::Created && !synced,
            palette,
            cx.listener(|this, _, window, cx| {
                this.set_sort_field(SortField::Created, window, cx);
            }),
        ))
        .child(sort_menu_item(
            "sort-field-size",
            "文件大小",
            opts.field == SortField::Size && !synced,
            palette,
            cx.listener(|this, _, window, cx| {
                this.set_sort_field(SortField::Size, window, cx);
            }),
        ))
        .child(menu_divider(palette))
        .child(sort_section_header("排序方向", palette))
        .child(sort_menu_item(
            "sort-dir-asc",
            "递增 ↑",
            opts.direction == SortDirection::Asc && !synced,
            palette,
            cx.listener(|this, _, window, cx| {
                this.set_sort_direction(SortDirection::Asc, window, cx);
            }),
        ))
        .child(sort_menu_item(
            "sort-dir-desc",
            "递减 ↓",
            opts.direction == SortDirection::Desc && !synced,
            palette,
            cx.listener(|this, _, window, cx| {
                this.set_sort_direction(SortDirection::Desc, window, cx);
            }),
        ))
        .child(menu_divider(palette))
        .child(sort_section_header("分组依据", palette))
        .child(sort_menu_item(
            "sort-group-none",
            "不分组",
            !opts.group_by_date && !synced,
            palette,
            cx.listener(|this, _, window, cx| {
                this.set_group_by_date(false, window, cx);
            }),
        ))
        .child(sort_menu_item(
            "sort-group-date",
            "按修改日期分组（匹配下载目录）",
            opts.group_by_date && !synced,
            palette,
            cx.listener(|this, _, window, cx| {
                this.set_group_by_date(true, window, cx);
            }),
        ))
        .child(menu_divider(palette))
        .child(sort_menu_item(
            "sort-sync-explorer",
            if synced {
                "跟随资源管理器（当前已同步）"
            } else {
                "自动跟随 Windows 资源管理器"
            },
            opts.sync_explorer,
            palette,
            cx.listener(|this, _, window, cx| {
                this.toggle_sync_explorer(window, cx);
            }),
        ))
}

fn sort_section_header(title: &'static str, palette: &ViewerPalette) -> impl IntoElement {
    div()
        .px(px(8.0))
        .pt(px(2.0))
        .pb(px(2.0))
        .text_size(px(11.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(palette.text_muted)
        .child(title)
}

fn menu_divider(palette: &ViewerPalette) -> impl IntoElement {
    div()
        .w_full()
        .h(px(1.0))
        .my(px(3.0))
        .bg(palette.border_subtle)
}

fn sort_menu_item(
    id: &'static str,
    label: &'static str,
    selected: bool,
    palette: &ViewerPalette,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w_full()
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .cursor_pointer()
        .text_size(px(12.0))
        .bg(if selected {
            palette.surface_active
        } else {
            gpui::transparent_black()
        })
        .text_color(if selected {
            palette.accent
        } else {
            palette.text_primary
        })
        .hover(|s| s.bg(palette.surface_hover))
        .on_mouse_down(MouseButton::Left, on_click)
        .child(label)
        .child(
            div()
                .text_size(px(11.0))
                .text_color(palette.accent)
                .child(if selected { "✓" } else { "" }),
        )
}
