use egui::{
    Align, Align2, Area, Color32, CornerRadius, CursorIcon, FontId, Id, Layout, Order, Rect,
    ResizeDirection, RichText, Sense, Stroke, StrokeKind, Ui, Vec2, ViewportCommand, pos2, vec2,
};

use crate::folder::{SortDirection, SortField};
use crate::model::ThemeMode;
use crate::ui::LuminaApp;
use crate::ui::theme::ViewerPalette;

/// Invisible 6px outer border resize handles for borderless Windows window resizing.
pub fn handle_borderless_window_resize(ctx: &egui::Context) {
    let (is_maximized, is_fullscreen) = ctx.input(|i| {
        (
            i.viewport().maximized.unwrap_or(false),
            i.viewport().fullscreen.unwrap_or(false),
        )
    });
    if is_maximized || is_fullscreen {
        return;
    }

    let screen = ctx.content_rect();
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let edge = 6.0;
    let corner = 12.0;

    let left = pos.x <= screen.left() + edge;
    let right = pos.x >= screen.right() - edge;
    let top = pos.y <= screen.top() + edge;
    let bottom = pos.y >= screen.bottom() - edge;

    let left_c = pos.x <= screen.left() + corner;
    let right_c = pos.x >= screen.right() - corner;
    let top_c = pos.y <= screen.top() + corner;
    let bottom_c = pos.y >= screen.bottom() - corner;

    let dir = if (left_c && top_c) && (left || top) {
        Some((ResizeDirection::NorthWest, CursorIcon::ResizeNwSe))
    } else if (right_c && top_c) && (right || top) {
        Some((ResizeDirection::NorthEast, CursorIcon::ResizeNeSw))
    } else if (left_c && bottom_c) && (left || bottom) {
        Some((ResizeDirection::SouthWest, CursorIcon::ResizeNeSw))
    } else if (right_c && bottom_c) && (right || bottom) {
        Some((ResizeDirection::SouthEast, CursorIcon::ResizeNwSe))
    } else if left {
        Some((ResizeDirection::West, CursorIcon::ResizeHorizontal))
    } else if right {
        Some((ResizeDirection::East, CursorIcon::ResizeHorizontal))
    } else if top {
        Some((ResizeDirection::North, CursorIcon::ResizeVertical))
    } else if bottom {
        Some((ResizeDirection::South, CursorIcon::ResizeVertical))
    } else {
        None
    };

    if let Some((resize_dir, cursor)) = dir {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(resize_dir));
        }
    }
}

pub fn render_titlebar(app: &mut LuminaApp, ctx: &egui::Context, palette: &ViewerPalette) {
    let screen = ctx.content_rect();
    let tb_rect = Rect::from_min_size(screen.min, vec2(screen.width(), 44.0));

    let (is_maximized, is_fullscreen) = ctx.input(|i| {
        (
            i.viewport().maximized.unwrap_or(false),
            i.viewport().fullscreen.unwrap_or(false),
        )
    });

    let title_text = app
        .active_image
        .as_ref()
        .map(|a| a.metadata.file_name.clone())
        .unwrap_or_else(|| "Lumina Image Viewer".to_string());

    let counter_text = app
        .navigator
        .position_display()
        .map(|(cur, total)| format!("{cur} / {total}"))
        .unwrap_or_default();

    let dim_badge = app.active_image.as_ref().map(|a| {
        let (ew, eh) = app
            .applied_transform()
            .effective_dimensions(a.metadata.width, a.metadata.height);
        if a.metadata.is_animated {
            format!(
                "{} × {} · {} · {} 帧",
                ew, eh, a.metadata.format_name, a.metadata.frame_count
            )
        } else {
            format!("{} × {} · {}", ew, eh, a.metadata.format_name)
        }
    });

    let sort_label = app
        .navigator
        .sort_options
        .short_label(app.navigator.synced_from_explorer);
    let sort_open = app.show_sort_menu;
    let info_open = app.show_info_panel;
    let fast_standby = app.fast_standby;
    let theme_icon = match app.theme_mode {
        ThemeMode::Dark => "☀",
        ThemeMode::Light => "☾",
    };

    Area::new(Id::unique("custom-titlebar"))
        .order(Order::Foreground)
        .fixed_pos(tb_rect.min)
        .show(ctx, |ui| {
            let (bg_rect, bg_resp) =
                ui.allocate_exact_size(tb_rect.size(), Sense::click_and_drag());
            if bg_resp.hovered() {
                app.chrome_hovered = true;
            }
            ui.painter()
                .rect_filled(bg_rect, 0.0, palette.surface_glass);
            ui.painter().line_segment(
                [bg_rect.left_bottom(), bg_rect.right_bottom()],
                Stroke::new(1.0, palette.border_subtle),
            );

            // Drag empty titlebar area to move window; double-click to maximize/restore
            if bg_resp.drag_started_by(egui::PointerButton::Primary) && !is_fullscreen {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
            if bg_resp.double_clicked_by(egui::PointerButton::Primary) && !is_fullscreen {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_maximized));
            }

            // Left section: brand mark + filename + counter + dimension pill
            let left_rect = Rect::from_min_max(
                pos2(bg_rect.left() + 12.0, bg_rect.top()),
                pos2(
                    (bg_rect.right() - 470.0).max(bg_rect.left() + 160.0),
                    bg_rect.bottom(),
                ),
            );
            let mut left_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(left_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            left_ui.spacing_mut().item_spacing = vec2(8.0, 0.0);

            // Brand diamond icon
            let (brand_r, _) = left_ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
            left_ui
                .painter()
                .rect_filled(brand_r, CornerRadius::same(6), palette.accent_soft);
            left_ui.painter().rect_stroke(
                brand_r,
                CornerRadius::same(6),
                Stroke::new(1.0, palette.accent),
                StrokeKind::Inside,
            );
            left_ui.painter().text(
                brand_r.center(),
                Align2::CENTER_CENTER,
                "◆",
                FontId::proportional(11.0),
                palette.accent,
            );

            // Filename (clipped cleanly if long)
            let max_title_w = (left_rect.width() - 250.0).max(90.0);
            left_ui.add(
                egui::Label::new(
                    RichText::new(&title_text)
                        .size(13.0)
                        .strong()
                        .color(palette.text_primary),
                )
                .truncate()
                .selectable(false),
            );
            let _ = max_title_w;

            if !counter_text.is_empty() {
                info_pill(&mut left_ui, &counter_text, palette);
            }
            if let Some(dim) = dim_badge.as_deref() {
                if info_pill_clickable(&mut left_ui, dim, "点击展开/隐藏图片详情 (I)", palette)
                    .clicked()
                {
                    app.toggle_info_panel();
                }
            }

            // Right section: Open, Sort, Standby ⚡, Theme, Info, Fullscreen, Win Min/Max/Close
            let right_rect = Rect::from_min_max(
                pos2(bg_rect.left() + 140.0, bg_rect.top()),
                pos2(bg_rect.right() - 6.0, bg_rect.bottom()),
            );
            let mut right_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(right_rect)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            right_ui.spacing_mut().item_spacing = vec2(4.0, 0.0);

            // Native-style window controls on far right (right-to-left order: Close, Max, Min)
            if win_ctrl_btn(
                &mut right_ui,
                "✕",
                true,
                if fast_standby {
                    "关闭窗口（秒开常驻：缩入托盘，Ctrl+Q 彻底退出）"
                } else {
                    "关闭窗口并退出"
                },
                palette,
            )
            .clicked()
            {
                app.request_close_or_hide(ctx);
            }

            if !is_fullscreen {
                if win_ctrl_btn(
                    &mut right_ui,
                    if is_maximized { "❐" } else { "□" },
                    false,
                    if is_maximized {
                        "还原窗口"
                    } else {
                        "最大化"
                    },
                    palette,
                )
                .clicked()
                {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_maximized));
                }
                if win_ctrl_btn(&mut right_ui, "─", false, "最小化", palette).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
            }

            // Small vertical separator
            let (sep_r, _) = right_ui.allocate_exact_size(vec2(7.0, 28.0), Sense::hover());
            right_ui.painter().line_segment(
                [
                    pos2(sep_r.center().x, sep_r.top() + 6.0),
                    pos2(sep_r.center().x, sep_r.bottom() - 6.0),
                ],
                Stroke::new(1.0, palette.border_subtle),
            );

            // Fullscreen
            if tb_icon_btn(
                &mut right_ui,
                if is_fullscreen { "⤡" } else { "⛶" },
                is_fullscreen,
                false,
                "全屏切换 (F11 / Enter)",
                palette,
            )
            .clicked()
            {
                app.toggle_fullscreen(ctx);
            }

            // Info panel toggle
            if tb_icon_btn(
                &mut right_ui,
                "ⓘ",
                info_open,
                false,
                "图片信息与 EXIF 面板 (I)",
                palette,
            )
            .clicked()
            {
                app.toggle_info_panel();
            }

            // Theme toggle
            if tb_icon_btn(
                &mut right_ui,
                theme_icon,
                false,
                false,
                "切换深色 / 浅色主题 (L)",
                palette,
            )
            .clicked()
            {
                app.toggle_theme(ctx);
            }

            // Fast Standby toggle ⚡
            if tb_icon_btn(
                &mut right_ui,
                "⚡",
                fast_standby,
                true,
                if fast_standby {
                    "秒开常驻：已开启（关闭缩入托盘，40ms 秒开；Ctrl+Q 彻底退出）"
                } else {
                    "秒开常驻：已关闭（点击开启后台托盘常驻）"
                },
                palette,
            )
            .clicked()
            {
                app.toggle_fast_standby();
            }

            // Sort & Group button (only when an image/folder is active)
            if app.active_image.is_some() {
                if tb_text_btn(
                    &mut right_ui,
                    &format!("⇅ {sort_label}"),
                    sort_open,
                    "排序与日期分组方式 (S)",
                    palette,
                )
                .clicked()
                {
                    app.toggle_sort_menu();
                }
            }

            // Open button
            if tb_text_btn(
                &mut right_ui,
                "打开",
                false,
                "打开图片文件 (Ctrl+O)",
                palette,
            )
            .clicked()
            {
                app.open_file_dialog(ctx);
            }
        });
}

pub fn render_sort_menu(app: &mut LuminaApp, ctx: &egui::Context, palette: &ViewerPalette) {
    if !app.show_sort_menu || app.active_image.is_none() {
        return;
    }

    let screen = ctx.content_rect();
    let opts = app.navigator.sort_options;
    let synced = app.navigator.synced_from_explorer;

    let area_resp = Area::new(Id::unique("sort-popover-menu"))
        .order(Order::Tooltip)
        .fixed_pos(pos2(
            (screen.right() - 296.0).max(16.0),
            screen.top() + 50.0,
        ))
        .show(ctx, |ui| {
            let frame = egui::Frame::new()
                .fill(palette.surface_panel)
                .stroke(Stroke::new(1.0, palette.border_subtle))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(egui::Margin::same(12));
            frame.show(ui, |ui| {
                ui.set_width(254.0);
                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);

                ui.label(
                    RichText::new("排序依据（按当前文件夹自动记忆）")
                        .size(11.0)
                        .color(palette.text_muted),
                );
                for field in [
                    SortField::Name,
                    SortField::Modified,
                    SortField::Created,
                    SortField::Size,
                ] {
                    let active = !synced && opts.field == field;
                    if menu_row_btn(ui, field.label(), active, palette).clicked() {
                        app.set_sort_field(field, ctx);
                    }
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                ui.label(
                    RichText::new("排序方向")
                        .size(11.0)
                        .color(palette.text_muted),
                );
                ui.horizontal(|ui| {
                    if menu_half_btn(
                        ui,
                        "递增 ↑",
                        !synced && opts.direction == SortDirection::Asc,
                        palette,
                    )
                    .clicked()
                    {
                        app.set_sort_direction(SortDirection::Asc, ctx);
                    }
                    if menu_half_btn(
                        ui,
                        "递减 ↓",
                        !synced && opts.direction == SortDirection::Desc,
                        palette,
                    )
                    .clicked()
                    {
                        app.set_sort_direction(SortDirection::Desc, ctx);
                    }
                });

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                ui.label(
                    RichText::new("分组与视图同步")
                        .size(11.0)
                        .color(palette.text_muted),
                );
                if menu_row_btn(
                    ui,
                    "按修改日期分组（匹配 Arke / 资源管理器）",
                    !synced && opts.group_by_date,
                    palette,
                )
                .clicked()
                {
                    app.set_group_by_date(!opts.group_by_date, ctx);
                }

                let sync_label = if synced {
                    "跟随 Windows 资源管理器（已同步）"
                } else {
                    "跟随 Windows 资源管理器视图顺序"
                };
                if menu_row_btn(ui, sync_label, opts.sync_explorer, palette).clicked() {
                    app.toggle_sync_explorer(ctx);
                }
            });
        });

    if area_resp.response.hovered() {
        app.chrome_hovered = true;
    }
    // Click outside popover closes it cleanly
    if ctx.input(|i| i.pointer.primary_pressed()) {
        if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
            if !area_resp.response.rect.contains(pos) && pos.y > 44.0 {
                app.show_sort_menu = false;
            }
        }
    }
}

fn info_pill(ui: &mut Ui, text: &str, palette: &ViewerPalette) {
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        FontId::proportional(11.0),
        palette.text_secondary,
    );
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(14.0, 8.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(11), palette.surface_hover);
    ui.painter()
        .galley(rect.min + vec2(7.0, 4.0), galley, palette.text_secondary);
}

fn info_pill_clickable(
    ui: &mut Ui,
    text: &str,
    tooltip: &str,
    palette: &ViewerPalette,
) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        FontId::proportional(11.0),
        palette.text_secondary,
    );
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(14.0, 8.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if resp.hovered() {
        palette.surface_active
    } else {
        palette.surface_hover
    };
    ui.painter().rect_filled(rect, CornerRadius::same(11), bg);
    ui.painter()
        .galley(rect.min + vec2(7.0, 4.0), galley, palette.text_secondary);
    resp.on_hover_text(tooltip)
}

fn tb_text_btn(
    ui: &mut Ui,
    text: &str,
    active: bool,
    tooltip: &str,
    palette: &ViewerPalette,
) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        FontId::proportional(12.0),
        if active {
            palette.accent
        } else {
            palette.text_secondary
        },
    );
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 16.0, 28.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if active {
        palette.surface_active
    } else if resp.hovered() {
        palette.surface_hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(8), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(12.0),
        if active {
            palette.accent
        } else if resp.hovered() {
            palette.text_primary
        } else {
            palette.text_secondary
        },
    );
    resp.on_hover_text(tooltip)
}

fn tb_icon_btn(
    ui: &mut Ui,
    symbol: &str,
    active: bool,
    amber_when_active: bool,
    tooltip: &str,
    palette: &ViewerPalette,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 28.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if active {
        if amber_when_active {
            palette.standby_on_bg
        } else {
            palette.surface_active
        }
    } else if resp.hovered() {
        palette.surface_hover
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active {
        if amber_when_active {
            palette.standby_on
        } else {
            palette.accent
        }
    } else if resp.hovered() {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    ui.painter().rect_filled(rect, CornerRadius::same(8), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        symbol,
        FontId::proportional(14.0),
        fg,
    );
    resp.on_hover_text(tooltip)
}

fn win_ctrl_btn(
    ui: &mut Ui,
    symbol: &str,
    is_close: bool,
    tooltip: &str,
    palette: &ViewerPalette,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(36.0, 28.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if resp.hovered() {
        if is_close {
            palette.danger_hover
        } else {
            palette.surface_hover
        }
    } else {
        Color32::TRANSPARENT
    };
    let fg = if resp.hovered() && is_close {
        Color32::WHITE
    } else if resp.hovered() {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    ui.painter().rect_filled(rect, CornerRadius::same(7), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        symbol,
        FontId::proportional(13.0),
        fg,
    );
    resp.on_hover_text(tooltip)
}

fn menu_row_btn(ui: &mut Ui, label: &str, active: bool, palette: &ViewerPalette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if active {
        palette.surface_active
    } else if resp.hovered() {
        palette.surface_hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(7), bg);
    let prefix = if active { "✓ " } else { "    " };
    ui.painter().text(
        pos2(rect.left() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        format!("{prefix}{label}"),
        FontId::proportional(12.0),
        if active {
            palette.accent
        } else {
            palette.text_primary
        },
    );
    resp
}

fn menu_half_btn(
    ui: &mut Ui,
    label: &str,
    active: bool,
    palette: &ViewerPalette,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(122.0, 28.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if active {
        palette.surface_active
    } else if resp.hovered() {
        palette.surface_hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(7), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(12.0),
        if active {
            palette.accent
        } else {
            palette.text_primary
        },
    );
    resp
}
