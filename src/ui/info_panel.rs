use gpui::prelude::FluentBuilder;
use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::ui::ImageViewer;
use crate::ui::theme::ViewerPalette;

pub fn render_info_panel(
    viewer: &ImageViewer,
    palette: &ViewerPalette,
    cx: &mut Context<ImageViewer>,
) -> impl IntoElement {
    let Some(active) = viewer.active_image.as_ref() else {
        return div().id("info-panel-empty");
    };
    let meta = &active.metadata;
    let desired_tx = viewer.desired_transform();
    let (eff_w, eff_h) = desired_tx.effective_dimensions(meta.width, meta.height);
    let path_str = meta.path.display().to_string();
    let folder_str = meta
        .path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "-".to_string());

    let transform_label = {
        let mut parts = Vec::new();
        if desired_tx.rotation.degrees() != 0 {
            parts.push(format!("{}°", desired_tx.rotation.degrees()));
        }
        if desired_tx.flip_h {
            parts.push("水平镜像".to_string());
        }
        if desired_tx.flip_v {
            parts.push("垂直镜像".to_string());
        }
        if parts.is_empty() {
            "原始方向".to_string()
        } else {
            parts.join(" · ")
        }
    };

    let mut exif_rows: Vec<(&'static str, String)> = Vec::new();
    if let Some(exif) = meta.exif.as_ref() {
        let camera = match (&exif.camera_make, &exif.camera_model) {
            (Some(make), Some(model)) => {
                if model.to_lowercase().starts_with(&make.to_lowercase()) {
                    Some(model.clone())
                } else {
                    Some(format!("{make} {model}"))
                }
            }
            (None, Some(model)) => Some(model.clone()),
            (Some(make), None) => Some(make.clone()),
            (None, None) => None,
        };
        if let Some(v) = camera {
            exif_rows.push(("相机", v));
        }
        if let Some(v) = &exif.lens_model {
            exif_rows.push(("镜头", v.clone()));
        }
        if let Some(v) = &exif.date_taken {
            exif_rows.push(("拍摄时间", v.clone()));
        }
        if let Some(v) = &exif.focal_length {
            exif_rows.push(("焦距", v.clone()));
        }
        if let Some(v) = &exif.f_number {
            exif_rows.push(("光圈", v.clone()));
        }
        if let Some(v) = &exif.exposure_time {
            exif_rows.push(("快门", v.clone()));
        }
        if let Some(v) = &exif.iso {
            exif_rows.push(("ISO", v.clone()));
        }
        if let Some(v) = &exif.color_space {
            exif_rows.push(("色彩空间", v.clone()));
        }
        if let Some(v) = &exif.software {
            exif_rows.push(("软件", v.clone()));
        }
    }

    div()
        .id("info-drawer")
        .absolute()
        .top(px(54.0))
        .right(px(14.0))
        .bottom(px(82.0))
        .w(px(312.0))
        .rounded(px(14.0))
        .bg(palette.surface_panel)
        .border_1()
        .border_color(palette.border_subtle)
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_move(cx.listener(|this, _, _window, cx| {
            this.mark_chrome_hovered(true, cx);
        }))
        // Consume scroll & mouse down so interacting with the drawer doesn't zoom/pan canvas
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_scroll(|_, _, cx| {
            cx.stop_propagation();
        })
        // Drawer Header
        .child(
            div()
                .px(px(16.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(palette.border_subtle)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child("图片与 EXIF 信息"),
                )
                .child(
                    div()
                        .id("close-info-btn")
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(palette.text_secondary)
                        .hover(|s| s.bg(palette.surface_hover).text_color(palette.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _window, cx| {
                                this.toggle_info_panel(cx);
                            }),
                        )
                        .child("✕"),
                ),
        )
        // Scrollable Body
        .child(
            div()
                .id("info-drawer-body")
                .flex_1()
                .overflow_y_scroll()
                .p(px(14.0))
                .flex()
                .flex_col()
                .gap(px(14.0))
                // Section 1: Image Geometry
                .child(
                    section_card("图像参数", palette)
                        .child(info_row("格式", meta.format_name.clone(), palette))
                        .child(info_row(
                            "分辨率",
                            format!("{} × {} px ({})", eff_w, eff_h, meta.megapixels()),
                            palette,
                        ))
                        .when(
                            meta.render_width != meta.width || meta.render_height != meta.height,
                            |el| {
                                el.child(info_row(
                                    "预览纹理",
                                    format!("{} × {} px", meta.render_width, meta.render_height),
                                    palette,
                                ))
                            },
                        )
                        .child(info_row("宽高比", meta.aspect_ratio_label(), palette))
                        .child(info_row(
                            "透明通道",
                            if meta.has_alpha {
                                "支持 (Alpha)"
                            } else {
                                "无"
                            }
                            .to_string(),
                            palette,
                        ))
                        .child(info_row(
                            "当前缩放",
                            format!("{}% · {}", viewer.viewport.zoom_percent(), transform_label),
                            palette,
                        ))
                        .when(meta.is_animated, |el| {
                            el.child(info_row(
                                "动图帧数",
                                format!("{} 帧", meta.frame_count),
                                palette,
                            ))
                        })
                        .when_some(meta.preview_note.clone(), |el, note| {
                            el.child(
                                div()
                                    .mt(px(4.0))
                                    .p(px(8.0))
                                    .rounded(px(7.0))
                                    .bg(palette.accent_soft)
                                    .text_size(px(11.0))
                                    .text_color(palette.accent)
                                    .child(note),
                            )
                        }),
                )
                // Section 2: File Details
                .child(
                    section_card("文件属性", palette)
                        .child(info_row("文件名", meta.file_name.clone(), palette))
                        .child(info_row("文件大小", meta.human_file_size(), palette))
                        .when_some(meta.modified_time.clone(), |el, dt| {
                            el.child(info_row("修改时间", dt, palette))
                        })
                        .child(info_row("目录", folder_str, palette))
                        .child(
                            div()
                                .mt(px(4.0))
                                .p(px(8.0))
                                .rounded(px(8.0))
                                .bg(palette.surface_hover)
                                .text_size(px(11.0))
                                .text_color(palette.text_muted)
                                .child(path_str),
                        ),
                )
                // Section 3: EXIF Camera Data
                .child(if exif_rows.is_empty() {
                    section_card("EXIF 拍摄信息", palette).child(
                        div()
                            .text_size(px(12.0))
                            .text_color(palette.text_muted)
                            .child("此图片未包含 EXIF 相机元数据"),
                    )
                } else {
                    let mut card = section_card("EXIF 拍摄信息", palette);
                    for (k, v) in exif_rows {
                        card = card.child(info_row(k, v, palette));
                    }
                    card
                })
                // Section 4: Windows System Actions
                .child(
                    section_card("Windows 快捷操作", palette)
                        .child(action_button(
                            "info-copy-path",
                            "复制完整路径 (Ctrl+Shift+C)",
                            palette,
                            cx.listener(|this, _, _window, cx| {
                                this.copy_current_path(cx);
                            }),
                        ))
                        .child(action_button(
                            "info-reveal",
                            "在资源管理器中定位 (Ctrl+E)",
                            palette,
                            cx.listener(|this, _, _window, cx| {
                                this.reveal_in_explorer(cx);
                            }),
                        ))
                        .child(action_button(
                            "info-wallpaper",
                            "设为 Windows 桌面壁纸",
                            palette,
                            cx.listener(|this, _, _window, cx| {
                                this.set_as_wallpaper(cx);
                            }),
                        ))
                        .child(action_button(
                            "info-default-apps",
                            "打开 Windows 默认应用设置",
                            palette,
                            cx.listener(|this, _, _window, cx| {
                                this.open_default_apps(cx);
                            }),
                        )),
                ),
        )
}

fn section_card(title: &'static str, palette: &ViewerPalette) -> gpui::Div {
    div()
        .p(px(12.0))
        .rounded(px(10.0))
        .bg(palette.surface_hover)
        .border_1()
        .border_color(palette.border_subtle)
        .flex()
        .flex_col()
        .gap(px(7.0))
        .child(
            div()
                .text_size(px(11.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.accent)
                .child(title),
        )
}

fn info_row(label: &'static str, value: String, palette: &ViewerPalette) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(palette.text_muted)
                .whitespace_nowrap()
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_right()
                .text_size(px(12.0))
                .text_color(palette.text_primary)
                .child(value),
        )
}

fn action_button(
    id: &'static str,
    label: &'static str,
    palette: &ViewerPalette,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w_full()
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(7.0))
        .bg(palette.surface_glass)
        .border_1()
        .border_color(palette.border_subtle)
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(palette.text_primary)
        .hover(|s| s.bg(palette.surface_active).text_color(palette.accent))
        .on_mouse_down(MouseButton::Left, on_click)
        .child(label)
}
