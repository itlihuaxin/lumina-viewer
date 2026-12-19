use egui::{
    Align2, Area, Color32, CornerRadius, CursorIcon, FontId, Id, Order, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};

use crate::ui::LuminaApp;
use crate::ui::theme::ViewerPalette;

pub fn render_info_panel(app: &mut LuminaApp, ctx: &egui::Context, palette: &ViewerPalette) {
    if !app.show_info_panel {
        return;
    }
    let Some(active) = app.active_image.as_ref() else {
        return;
    };

    let meta = active.metadata.clone();
    let (eff_w, eff_h) = app
        .applied_transform()
        .effective_dimensions(meta.width, meta.height);
    let rotation_deg = app.desired_transform().rotation.degrees();
    let zoom_pct = app.viewport.zoom_percent();
    let file_actions_enabled = app.actionable_displayed_path().is_some();

    let screen = ctx.content_rect();
    let panel_w = 316.0;
    let panel_h = (screen.height() - 68.0).max(200.0);

    let area_resp = Area::new(Id::unique("exif-info-drawer"))
        .order(Order::Foreground)
        .fixed_pos(pos2(screen.right() - panel_w - 10.0, screen.top() + 52.0))
        .show(ctx, |ui| {
            let frame = egui::Frame::new()
                .fill(palette.surface_panel)
                .stroke(Stroke::new(1.0, palette.border_subtle))
                .corner_radius(CornerRadius::same(16))
                .inner_margin(egui::Margin::same(16));

            frame.show(ui, |ui| {
                ui.set_width(panel_w - 32.0);
                ui.set_max_height(panel_h - 32.0);

                // Header
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("图片信息")
                            .size(14.5)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
                        if resp.hovered() {
                            ctx.set_cursor_icon(CursorIcon::PointingHand);
                            ui.painter().rect_filled(
                                r,
                                CornerRadius::same(7),
                                palette.surface_hover,
                            );
                        }
                        ui.painter().text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            "✕",
                            FontId::proportional(12.0),
                            palette.text_secondary,
                        );
                        if resp.clicked() {
                            app.toggle_info_panel();
                        }
                    });
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                ScrollArea::vertical()
                    .max_height((panel_h - 170.0).max(100.0))
                    .show(ui, |ui| {
                        section_title(ui, "基础属性", palette);
                        info_row(ui, "文件名", &meta.file_name, palette);
                        info_row(ui, "格式", &meta.format_name, palette);
                        info_row(ui, "原始尺寸", &format!("{eff_w} × {eff_h} px"), palette);
                        info_row(ui, "像素量", &meta.megapixels(), palette);
                        info_row(ui, "宽高比", &meta.aspect_ratio_label(), palette);
                        if meta.render_width != meta.width || meta.render_height != meta.height {
                            info_row(
                                ui,
                                "预览尺寸",
                                &format!(
                                    "{} × {} px（安全缩放）",
                                    meta.render_width, meta.render_height
                                ),
                                palette,
                            );
                        }
                        info_row(ui, "文件大小", &meta.human_file_size(), palette);
                        info_row(ui, "当前缩放", &format!("{zoom_pct}%"), palette);
                        if rotation_deg != 0 {
                            info_row(ui, "当前旋转", &format!("{rotation_deg}°"), palette);
                        }
                        if meta.is_animated {
                            info_row(ui, "动图帧数", &format!("{} 帧", meta.frame_count), palette);
                        }
                        if let Some(ref mt) = meta.modified_time {
                            info_row(ui, "修改时间", mt, palette);
                        }
                        info_row(ui, "文件路径", &meta.path.display().to_string(), palette);

                        if let Some(ref exif) = meta.exif {
                            ui.add_space(10.0);
                            section_title(ui, "EXIF 拍摄信息", palette);
                            if let Some(ref v) = exif.camera_make {
                                info_row(ui, "厂商", v, palette);
                            }
                            if let Some(ref v) = exif.camera_model {
                                info_row(ui, "机型", v, palette);
                            }
                            if let Some(ref v) = exif.lens_model {
                                info_row(ui, "镜头", v, palette);
                            }
                            if let Some(ref v) = exif.focal_length {
                                info_row(ui, "焦距", v, palette);
                            }
                            if let Some(ref v) = exif.f_number {
                                info_row(ui, "光圈", v, palette);
                            }
                            if let Some(ref v) = exif.exposure_time {
                                info_row(ui, "快门", v, palette);
                            }
                            if let Some(ref v) = exif.iso {
                                info_row(ui, "ISO", v, palette);
                            }
                            if let Some(ref v) = exif.date_taken {
                                info_row(ui, "拍摄时间", v, palette);
                            }
                            if let Some(o) = exif.orientation {
                                info_row(ui, "方向标签", &format!("EXIF #{o}"), palette);
                            }
                        }
                    });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);

                // Quick action buttons
                if panel_action_btn(ui, "在资源管理器中定位", file_actions_enabled, palette)
                    .clicked()
                {
                    app.reveal_in_explorer();
                }
                ui.add_space(6.0);
                if panel_action_btn(ui, "设为 Windows 桌面壁纸", file_actions_enabled, palette)
                    .clicked()
                {
                    app.set_as_wallpaper();
                }
                ui.add_space(6.0);
                if panel_action_btn(ui, "设为 Windows 默认图片查看器", true, palette).clicked()
                {
                    app.open_default_apps();
                }
            });
        });

    if area_resp.response.hovered() {
        app.chrome_hovered = true;
    }
}

fn section_title(ui: &mut Ui, title: &str, palette: &ViewerPalette) {
    ui.label(
        RichText::new(title)
            .size(11.0)
            .strong()
            .color(palette.accent),
    );
    ui.add_space(4.0);
}

fn info_row(ui: &mut Ui, label: &str, value: &str, palette: &ViewerPalette) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(label).size(11.5).color(palette.text_muted));
        ui.add_space(4.0);
        ui.label(RichText::new(value).size(11.5).color(palette.text_primary));
    });
    ui.add_space(3.0);
}

fn panel_action_btn(
    ui: &mut Ui,
    label: &str,
    enabled: bool,
    palette: &ViewerPalette,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if !enabled {
        Color32::TRANSPARENT
    } else if resp.hovered() {
        palette.surface_active
    } else {
        palette.surface_hover
    };
    let fg = if !enabled {
        palette.text_muted
    } else if resp.hovered() {
        palette.accent
    } else {
        palette.text_primary
    };
    ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(9),
        Stroke::new(1.0, palette.border_subtle),
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(12.0),
        fg,
    );
    resp
}
