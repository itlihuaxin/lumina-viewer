pub mod canvas;
pub mod controls;
pub mod info_panel;
pub mod theme;
pub mod titlebar;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Bounds, Context, ExternalPaths, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseDownEvent, MouseMoveEvent, ParentElement, PinchEvent, Pixels, Point, Render,
    RenderImage, ScrollDelta, ScrollEvent, Styled, Task, Window, div,
};

use crate::config::AppConfig;
use crate::folder::FolderNavigator;
use crate::image_engine::decode::apply_transform;
use crate::image_engine::{ImageCache, LoadedImage, build_render_image};
use crate::model::{FitMode, ThemeMode, TransformState, ViewportState};
use crate::ui::canvas::render_canvas_layer;
use crate::ui::controls::{render_bottom_dock, render_side_nav_arrows, render_toast};
use crate::ui::info_panel::render_info_panel;
use crate::ui::theme::ViewerPalette;
use crate::ui::titlebar::render_titlebar;
use crate::windows_integration;

pub struct ImageViewer {
    focus_handle: FocusHandle,
    config: AppConfig,

    pub navigator: FolderNavigator,
    cache: ImageCache,
    prefetching: HashSet<PathBuf>,

    pub active_image: Option<LoadedImage>,
    pub active_render: Option<Arc<RenderImage>>,
    transformed_render: Option<Arc<RenderImage>>,

    pub transform: TransformState,
    pub viewport: ViewportState,
    pub current_frame: usize,
    pub animation_playing: bool,

    pub theme_mode: ThemeMode,
    pub show_checkerboard: bool,
    pub show_info_panel: bool,

    pub is_loading: bool,
    pub load_error: Option<String>,
    pub toast_message: Option<String>,

    pub is_dragging: bool,
    drag_last_pos: Option<Point<Pixels>>,
    canvas_bounds: Bounds<Pixels>,

    pub chrome_visible: bool,
    chrome_hovered: bool,

    load_generation: u64,
    load_task: Option<Task<()>>,
    animation_task: Option<Task<()>>,
    idle_task: Option<Task<()>>,
    toast_task: Option<Task<()>>,
    _ipc_task: Option<Task<()>>,
}

impl Focusable for ImageViewer {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ImageViewer {
    pub fn new(
        initial_path: Option<PathBuf>,
        ipc_rx: Option<Receiver<Option<PathBuf>>>,
        config: AppConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let theme_mode = config.theme_mode();
        let show_checkerboard = config.show_checkerboard;
        let show_info_panel = config.show_info_panel;

        let mut viewer = Self {
            focus_handle,
            config,
            navigator: FolderNavigator::default(),
            cache: ImageCache::default(),
            prefetching: HashSet::new(),
            active_image: None,
            active_render: None,
            transformed_render: None,
            transform: TransformState::default(),
            viewport: ViewportState::default(),
            current_frame: 0,
            animation_playing: true,
            theme_mode,
            show_checkerboard,
            show_info_panel,
            is_loading: false,
            load_error: None,
            toast_message: None,
            is_dragging: false,
            drag_last_pos: None,
            canvas_bounds: Bounds::default(),
            chrome_visible: true,
            chrome_hovered: false,
            load_generation: 0,
            load_task: None,
            animation_task: None,
            idle_task: None,
            toast_task: None,
            _ipc_task: None,
        };

        if let Some(rx) = ipc_rx {
            viewer.start_ipc_poller(rx, window, cx);
        }

        if let Some(path) = initial_path {
            viewer.open_path(&path, window, cx);
        }

        viewer
    }

    fn start_ipc_poller(
        &mut self,
        rx: Receiver<Option<PathBuf>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self._ipc_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                let mut latest: Option<Option<PathBuf>> = None;
                while let Ok(msg) = rx.try_recv() {
                    latest = Some(msg);
                }
                if let Some(incoming) = latest {
                    let ok = this.update_in(cx, |viewer, window, cx| {
                        window.activate_window();
                        if let Some(path) = incoming {
                            viewer.open_path(&path, window, cx);
                        }
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            }
        }));
    }

    pub fn open_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.navigator.open_path(path) {
            self.load_image(target, window, cx);
        } else {
            self.load_error = Some(format!("未在 {} 中找到可支持的图片文件", path.display()));
            self.active_image = None;
            self.active_render = None;
            cx.notify();
        }
    }

    fn load_image(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        self.load_error = None;
        self.transform.reset();
        self.viewport = ViewportState::default();
        self.current_frame = 0;
        self.animation_playing = true;
        self.animation_task = None;

        // Release any previous transformed GPU texture
        if let Some(old_tx) = self.transformed_render.take() {
            cx.drop_image(old_tx, Some(window));
        }

        // Fast path: cache hit (0ms instant switch!)
        if let Some(cached) = self.cache.get(&path) {
            self.apply_loaded_image(cached, window, cx);
            self.schedule_prefetch(window, cx);
            return;
        }

        self.is_loading = true;
        cx.notify();

        let target_path = path.clone();
        self.load_task = Some(cx.spawn_in(window, async move |this, cx| {
            let decode_result = cx
                .background_executor()
                .spawn(async move { LoadedImage::load_from_path(&target_path) })
                .await;

            let _ = this.update_in(cx, |viewer, window, cx| {
                if viewer.load_generation != generation {
                    return;
                }
                viewer.is_loading = false;
                match decode_result {
                    Ok(loaded) => {
                        let evicted = viewer.cache.insert(path, loaded.clone());
                        for old in evicted {
                            cx.drop_image(old, Some(window));
                        }
                        viewer.apply_loaded_image(loaded, window, cx);
                        viewer.schedule_prefetch(window, cx);
                    }
                    Err(err) => {
                        viewer.active_image = None;
                        viewer.active_render = None;
                        viewer.load_error = Some(err);
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn apply_loaded_image(
        &mut self,
        loaded: LoadedImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!("{} — Lumina", loaded.decoded.metadata.file_name);
        window.set_window_title(&title);

        let is_animated = loaded.decoded.metadata.is_animated;
        let meta = &loaded.decoded.metadata;
        self.sync_fit_for_dimensions(meta.width, meta.height);

        self.active_render = Some(loaded.base_render.clone());
        self.active_image = Some(loaded);
        self.is_loading = false;
        self.load_error = None;

        if is_animated {
            self.start_animation_loop(window, cx);
        }

        self.bump_chrome_activity(window, cx);
        cx.notify();
    }

    fn schedule_prefetch(&mut self, window: &Window, cx: &mut Context<Self>) {
        let targets = self.navigator.prefetch_targets();
        for target in targets {
            if self.cache.contains(&target) || self.prefetching.contains(&target) {
                continue;
            }
            self.prefetching.insert(target.clone());
            let path_for_bg = target.clone();
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { LoadedImage::load_from_path(&path_for_bg) })
                    .await;
                let _ = this.update_in(cx, |viewer, window, cx| {
                    viewer.prefetching.remove(&target);
                    if let Ok(loaded) = res {
                        let evicted = viewer.cache.insert(target, loaded);
                        for old in evicted {
                            // Never drop the image currently displayed on screen
                            let keep = viewer
                                .active_render
                                .as_ref()
                                .is_some_and(|cur| cur.id == old.id);
                            if !keep {
                                cx.drop_image(old, Some(window));
                            }
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn start_animation_loop(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.animation_task = None;
        let Some(active) = self.active_image.as_ref() else {
            return;
        };
        if !active.decoded.metadata.is_animated || !self.animation_playing {
            return;
        }
        let generation = self.load_generation;
        self.animation_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let delay_ms = this
                    .read_with(cx, |viewer, _| {
                        if !viewer.animation_playing || viewer.load_generation != generation {
                            return None;
                        }
                        viewer
                            .active_image
                            .as_ref()
                            .and_then(|img| img.decoded.frames.get(viewer.current_frame))
                            .map(|f| f.delay_ms.max(16))
                    })
                    .ok()
                    .flatten();

                let Some(ms) = delay_ms else {
                    break;
                };

                cx.background_executor()
                    .timer(Duration::from_millis(ms as u64))
                    .await;

                let keep_going = this
                    .update_in(cx, |viewer, _window, cx| {
                        if !viewer.animation_playing || viewer.load_generation != generation {
                            return false;
                        }
                        if let Some(img) = viewer.active_image.as_ref() {
                            let count = img.decoded.frames.len();
                            if count > 1 {
                                viewer.current_frame = (viewer.current_frame + 1) % count;
                                cx.notify();
                                return true;
                            }
                        }
                        false
                    })
                    .unwrap_or(false);

                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn rebuild_transformed_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old_tx) = self.transformed_render.take() {
            cx.drop_image(old_tx, Some(window));
        }
        let Some(active) = self.active_image.as_ref() else {
            return;
        };
        if self.transform.is_identity() {
            self.active_render = Some(active.base_render.clone());
        } else {
            let new_render = build_render_image(&active.decoded.frames, self.transform);
            self.active_render = Some(new_render.clone());
            self.transformed_render = Some(new_render);
        }
        let meta = &active.decoded.metadata;
        let (eff_w, eff_h) = self.transform.effective_dimensions(meta.width, meta.height);
        if self.viewport.fit_mode == FitMode::FitToWindow {
            self.sync_fit_for_dimensions(eff_w, eff_h);
        }
        cx.notify();
    }

    pub fn update_canvas_bounds(&mut self, bounds: Bounds<Pixels>) {
        self.canvas_bounds = bounds;
        if self.viewport.fit_mode == FitMode::FitToWindow {
            if let Some(active) = self.active_image.as_ref() {
                let meta = &active.decoded.metadata;
                let (eff_w, eff_h) = self.transform.effective_dimensions(meta.width, meta.height);
                self.sync_fit_for_dimensions(eff_w, eff_h);
            }
        }
    }

    fn effective_canvas_size(&self) -> (f32, f32) {
        let w = f32::from(self.canvas_bounds.size.width).max(200.0);
        let h = f32::from(self.canvas_bounds.size.height).max(200.0);
        let right_inset = if self.show_info_panel { 326.0 } else { 0.0 };
        ((w - right_inset).max(120.0), h)
    }

    fn sync_fit_for_dimensions(&mut self, img_w: u32, img_h: u32) {
        if f32::from(self.canvas_bounds.size.width) > 10.0
            && f32::from(self.canvas_bounds.size.height) > 10.0
        {
            let (vw, vh) = self.effective_canvas_size();
            self.viewport.set_fit(img_w as f32, img_h as f32, vw, vh);
        } else {
            self.viewport.fit_mode = FitMode::FitToWindow;
            self.viewport.pan_x = 0.0;
            self.viewport.pan_y = 0.0;
        }
    }

    // ---- Navigation ----

    pub fn next_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.navigator.next() {
            self.load_image(path, window, cx);
        }
    }

    pub fn prev_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.navigator.prev() {
            self.load_image(path, window, cx);
        }
    }

    pub fn first_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.navigator.first() {
            self.load_image(path, window, cx);
        }
    }

    pub fn last_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.navigator.last() {
            self.load_image(path, window, cx);
        }
    }

    // ---- Viewport & Transform ----

    pub fn fit_to_window(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active) = self.active_image.as_ref() {
            let meta = &active.decoded.metadata;
            let (eff_w, eff_h) = self.transform.effective_dimensions(meta.width, meta.height);
            self.sync_fit_for_dimensions(eff_w, eff_h);
            cx.notify();
        }
    }

    pub fn set_actual_size(&mut self, cx: &mut Context<Self>) {
        if self.active_image.is_some() {
            self.viewport.set_actual_size();
            self.show_toast("100% 原始尺寸", cx);
            cx.notify();
        }
    }

    pub fn toggle_fit_or_actual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewport.fit_mode == FitMode::ActualSize {
            self.fit_to_window(window, cx);
            self.show_toast("适应窗口", cx);
        } else {
            self.set_actual_size(cx);
        }
    }

    pub fn zoom_step(&mut self, zoom_in: bool, cx: &mut Context<Self>) {
        if self.active_image.is_some() {
            self.viewport.zoom_step(zoom_in);
            cx.notify();
        }
    }

    pub fn rotate_cw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_image.is_some() {
            self.transform.rotation = self.transform.rotation.rotate_cw();
            self.rebuild_transformed_render(window, cx);
        }
    }

    pub fn rotate_ccw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_image.is_some() {
            self.transform.rotation = self.transform.rotation.rotate_ccw();
            self.rebuild_transformed_render(window, cx);
        }
    }

    pub fn flip_horizontal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_image.is_some() {
            self.transform.flip_h = !self.transform.flip_h;
            self.rebuild_transformed_render(window, cx);
        }
    }

    pub fn flip_vertical(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_image.is_some() {
            self.transform.flip_v = !self.transform.flip_v;
            self.rebuild_transformed_render(window, cx);
        }
    }

    pub fn toggle_animation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active) = self.active_image.as_ref() {
            if active.decoded.metadata.is_animated {
                self.animation_playing = !self.animation_playing;
                if self.animation_playing {
                    self.start_animation_loop(window, cx);
                    self.show_toast("继续播放动图", cx);
                } else {
                    self.animation_task = None;
                    self.show_toast("已暂停动图", cx);
                }
                cx.notify();
                return;
            }
        }
        // For static images, Space resets view to Fit
        self.fit_to_window(window, cx);
    }

    // ---- Appearance & Panels ----

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.theme_mode = self.theme_mode.toggle();
        self.config.dark_mode = self.theme_mode == ThemeMode::Dark;
        self.config.save();
        cx.notify();
    }

    pub fn toggle_checkerboard(&mut self, cx: &mut Context<Self>) {
        self.show_checkerboard = !self.show_checkerboard;
        self.config.show_checkerboard = self.show_checkerboard;
        self.config.save();
        self.show_toast(
            if self.show_checkerboard {
                "透明棋盘格：开启"
            } else {
                "透明棋盘格：关闭"
            },
            cx,
        );
        cx.notify();
    }

    pub fn toggle_info_panel(&mut self, cx: &mut Context<Self>) {
        self.show_info_panel = !self.show_info_panel;
        self.config.show_info_panel = self.show_info_panel;
        self.config.save();
        if self.show_info_panel {
            self.chrome_visible = true;
        }
        if self.viewport.fit_mode == FitMode::FitToWindow {
            if let Some(active) = self.active_image.as_ref() {
                let meta = &active.decoded.metadata;
                let (eff_w, eff_h) = self.transform.effective_dimensions(meta.width, meta.height);
                self.sync_fit_for_dimensions(eff_w, eff_h);
            }
        }
        cx.notify();
    }

    pub fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.toggle_fullscreen();
        cx.notify();
    }

    // ---- Windows System Integration ----

    pub fn open_file_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self.navigator.directory.clone();
        cx.spawn_in(window, async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move { windows_integration::pick_image_file(initial_dir.as_deref()) })
                .await;
            if let Some(path) = picked {
                let _ = this.update_in(cx, |viewer, window, cx| {
                    viewer.open_path(&path, window, cx);
                });
            }
        })
        .detach();
    }

    pub fn open_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self.navigator.directory.clone();
        cx.spawn_in(window, async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move { windows_integration::pick_folder(initial_dir.as_deref()) })
                .await;
            if let Some(path) = picked {
                let _ = this.update_in(cx, |viewer, window, cx| {
                    viewer.open_path(&path, window, cx);
                });
            }
        })
        .detach();
    }

    pub fn copy_current_image(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active_image.as_ref() else {
            return;
        };
        let frame_idx = self
            .current_frame
            .min(active.decoded.frames.len().saturating_sub(1));
        let Some(frame) = active.decoded.frames.get(frame_idx) else {
            return;
        };
        let rgba = if self.transform.is_identity() {
            frame.rgba.clone()
        } else {
            apply_transform(&frame.rgba, self.transform)
        };
        let (w, h) = rgba.dimensions();
        match windows_integration::copy_image_to_clipboard(w as usize, h as usize, rgba.as_raw()) {
            Ok(()) => self.show_toast("已复制图片到剪贴板", cx),
            Err(e) => self.show_toast(e, cx),
        }
    }

    pub fn copy_current_path(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.navigator.current() else {
            return;
        };
        match windows_integration::copy_text_to_clipboard(&path.display().to_string()) {
            Ok(()) => self.show_toast("已复制文件路径", cx),
            Err(e) => self.show_toast(e, cx),
        }
    }

    pub fn reveal_in_explorer(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.navigator.current() else {
            return;
        };
        if let Err(e) = windows_integration::reveal_in_explorer(path) {
            self.show_toast(e, cx);
        }
    }

    pub fn set_as_wallpaper(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.navigator.current().cloned() else {
            return;
        };
        match windows_integration::set_as_desktop_wallpaper(&path) {
            Ok(()) => self.show_toast("已设为 Windows 桌面壁纸", cx),
            Err(e) => self.show_toast(e, cx),
        }
    }

    pub fn open_default_apps(&mut self, cx: &mut Context<Self>) {
        match windows_integration::open_windows_default_apps() {
            Ok(()) => self.show_toast("已打开 Windows 默认应用设置", cx),
            Err(e) => self.show_toast(e, cx),
        }
    }

    pub fn delete_current_to_recycle_bin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.navigator.current().cloned() else {
            return;
        };
        match windows_integration::move_to_recycle_bin(&path) {
            Ok(()) => {
                if let Some(old) = self.cache.remove(&path) {
                    cx.drop_image(old, Some(window));
                }
                if let Some(old_tx) = self.transformed_render.take() {
                    cx.drop_image(old_tx, Some(window));
                }
                if let Some(next_path) = self.navigator.remove_current() {
                    self.show_toast("已移至 Windows 回收站", cx);
                    self.load_image(next_path, window, cx);
                } else {
                    self.active_image = None;
                    self.active_render = None;
                    window.set_window_title("Lumina Image Viewer");
                    self.show_toast("已移至回收站（当前目录已空）", cx);
                    cx.notify();
                }
            }
            Err(e) => self.show_toast(e, cx),
        }
    }

    // ---- Canvas Pointer & Wheel Events ----

    pub fn handle_canvas_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if event.click_count >= 2 {
            self.toggle_fit_or_actual(window, cx);
            return;
        }
        self.is_dragging = true;
        self.drag_last_pos = Some(event.position);
        cx.notify();
    }

    pub fn handle_canvas_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.is_dragging && event.dragging() {
            if let Some(prev) = self.drag_last_pos {
                let dx = f32::from(event.position.x) - f32::from(prev.x);
                let dy = f32::from(event.position.y) - f32::from(prev.y);
                self.viewport.pan_by(dx, dy);
                self.drag_last_pos = Some(event.position);
                cx.notify();
            }
        } else if self.is_dragging {
            self.is_dragging = false;
            self.drag_last_pos = None;
            cx.notify();
        }
    }

    pub fn handle_canvas_mouse_up(&mut self, cx: &mut Context<Self>) {
        if self.is_dragging {
            self.is_dragging = false;
            self.drag_last_pos = None;
            cx.notify();
        }
    }

    pub fn handle_canvas_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.active_image.is_none() {
            return;
        }
        let delta_y = match event.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 48.0,
        };
        if delta_y.abs() < 1e-4 {
            return;
        }

        // Smooth exponential zoom anchored exactly at mouse cursor
        let clamped = delta_y.clamp(-5.0, 5.0);
        let factor = 1.14_f32.powf(clamped);
        let (rel_x, rel_y) = self.cursor_relative_to_canvas_center(event.position);
        self.viewport.zoom_around_cursor(factor, rel_x, rel_y);
        cx.notify();
    }

    pub fn handle_canvas_pinch(&mut self, event: &PinchEvent, cx: &mut Context<Self>) {
        if self.active_image.is_none() || event.delta.abs() < 1e-4 {
            return;
        }
        let factor = (1.0 + event.delta).clamp(0.5, 2.0);
        let (rel_x, rel_y) = self.cursor_relative_to_canvas_center(event.position);
        self.viewport.zoom_around_cursor(factor, rel_x, rel_y);
        cx.notify();
    }

    fn cursor_relative_to_canvas_center(&self, pos: Point<Pixels>) -> (f32, f32) {
        let (vw, vh) = self.effective_canvas_size();
        let center_x = f32::from(self.canvas_bounds.origin.x) + vw * 0.5;
        let center_y = f32::from(self.canvas_bounds.origin.y) + vh * 0.5;
        (f32::from(pos.x) - center_x, f32::from(pos.y) - center_y)
    }

    // ---- Auto-hide Floating Chrome & Toasts ----

    pub fn mark_chrome_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.chrome_hovered = hovered;
        if hovered && !self.chrome_visible {
            self.chrome_visible = true;
            cx.notify();
        }
    }

    fn bump_chrome_activity(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.chrome_visible {
            self.chrome_visible = true;
            cx.notify();
        }
        if self.active_image.is_none() || self.show_info_panel {
            self.idle_task = None;
            return;
        }
        self.idle_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2400))
                .await;
            let _ = this.update_in(cx, |viewer, _window, cx| {
                if viewer.active_image.is_some()
                    && !viewer.show_info_panel
                    && !viewer.chrome_hovered
                    && !viewer.is_dragging
                {
                    viewer.chrome_visible = false;
                    cx.notify();
                }
            });
        }));
    }

    pub fn show_toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.toast_message = Some(msg.into());
        cx.notify();
        self.toast_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1900))
                .await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.toast_message = None;
                cx.notify();
            });
        }));
    }

    // ---- Keyboard Shortcuts ----

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.to_ascii_lowercase();
        let ctrl = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;

        match (ctrl, shift, key.as_str()) {
            // File & Windows actions
            (true, false, "o") => self.open_file_dialog(window, cx),
            (true, true, "o") => self.open_folder_dialog(window, cx),
            (true, false, "c") => self.copy_current_image(cx),
            (true, true, "c") => self.copy_current_path(cx),
            (true, false, "e") => self.reveal_in_explorer(cx),
            (true, false, "r") => self.rotate_cw(window, cx),
            (true, false, "l") => self.rotate_ccw(window, cx),
            (true, false, "=") | (true, false, "+") => self.zoom_step(true, cx),
            (true, false, "-") => self.zoom_step(false, cx),
            (true, false, "0") => self.fit_to_window(window, cx),
            (true, false, "1") => self.set_actual_size(cx),
            (true, false, "w") => window.remove_window(),

            // Navigation
            (false, _, "right") | (false, false, "d") | (false, _, "pagedown") => {
                self.next_image(window, cx)
            }
            (false, _, "left") | (false, false, "a") | (false, _, "pageup") => {
                self.prev_image(window, cx)
            }
            (false, _, "home") => self.first_image(window, cx),
            (false, _, "end") => self.last_image(window, cx),

            // Zoom & Fit
            (false, _, "=") | (false, _, "+") => self.zoom_step(true, cx),
            (false, _, "-") => self.zoom_step(false, cx),
            (false, false, "0") | (false, false, "f") => self.fit_to_window(window, cx),
            (false, false, "1") => self.set_actual_size(cx),

            // Rotate & Flip
            (false, false, "r") => self.rotate_cw(window, cx),
            (false, true, "r") => self.rotate_ccw(window, cx),
            (false, false, "h") => self.flip_horizontal(window, cx),
            (false, false, "v") => self.flip_vertical(window, cx),

            // Animation / Reset
            (false, false, "space") => self.toggle_animation(window, cx),

            // Fullscreen / UI Toggles
            (false, _, "f11") | (false, false, "enter") => self.toggle_fullscreen(window, cx),
            (false, false, "i") => self.toggle_info_panel(cx),
            (false, false, "t") => self.toggle_checkerboard(cx),
            (false, false, "l") => self.toggle_theme(cx),
            (false, false, "delete") => self.delete_current_to_recycle_bin(window, cx),
            (false, _, "escape") => {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                    cx.notify();
                } else if self.show_info_panel {
                    self.toggle_info_panel(cx);
                }
            }
            _ => {}
        }
    }
}

impl Render for ImageViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ViewerPalette::for_mode(self.theme_mode);
        let show_chrome =
            self.chrome_visible || self.active_image.is_none() || self.show_info_panel;

        div()
            .id("lumina-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(palette.canvas_bg)
            .text_color(palette.text_primary)
            .font_family("Segoe UI")
            .on_key_down(cx.listener(|this, event, window, cx| {
                this.handle_key_down(event, window, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                // Reset chrome_hovered when moving over central canvas area
                let y = f32::from(event.position.y);
                let h = f32::from(window.viewport_size().height);
                if y > 52.0 && y < h - 84.0 {
                    this.chrome_hovered = false;
                }
                this.bump_chrome_activity(window, cx);
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                if let Some(first) = paths.paths().first() {
                    this.open_path(first, window, cx);
                }
            }))
            // Layer 1: Edge-to-edge GPU image viewport (or welcome / error state)
            .child(render_canvas_layer(self, &palette, cx))
            // Layer 2: Floating translucent edge navigation arrows
            .when(show_chrome, |el| {
                el.child(render_side_nav_arrows(self, &palette, cx))
            })
            // Layer 3: Custom borderless floating titlebar
            .when(show_chrome, |el| {
                el.child(render_titlebar(self, &palette, window, cx))
            })
            // Layer 4: Collapsible EXIF & metadata drawer
            .when(self.show_info_panel && self.active_image.is_some(), |el| {
                el.child(render_info_panel(self, &palette, cx))
            })
            // Layer 5: Floating translucent bottom dock toolbar
            .when(show_chrome, |el| {
                el.child(render_bottom_dock(self, &palette, cx))
            })
            // Layer 6: Toast notification overlay
            .child(render_toast(self, &palette))
    }
}
