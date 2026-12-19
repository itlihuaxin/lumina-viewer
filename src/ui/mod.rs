pub mod canvas;
pub mod controls;
pub mod info_panel;
pub mod theme;
pub mod titlebar;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Bounds, Context, ExternalPaths, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseDownEvent, MouseMoveEvent, ParentElement, PinchEvent, Pixels, Point, Render,
    RenderImage, ScrollDelta, ScrollEvent, Styled, Task, Window, div,
};

use crate::config::AppConfig;
use crate::folder::{
    FolderNavigator, SortDirection, SortField, SortOptions, paths_equal, strip_verbatim_prefix,
};
use crate::image_engine::budget::{DecodeRole, InflightBudget};
use crate::image_engine::decode::estimate_decoded_frame_bytes;
use crate::image_engine::loader::{
    AcquireJob, LoadCoordinator, LoadKey, run_foreground_job, run_prefetched_probe_and_decode,
};
use crate::image_engine::{
    ImageCache, LoadedImage, PREFETCH_BUDGET_SKIP_PREFIX, build_transformed_render,
    extract_frame_rgba,
};
use crate::model::session::{DeleteBlockReason, DeleteError, DisplaySession, TransformTracker};
use crate::model::{FitMode, ThemeMode, TransformState, ViewportState};
use crate::ui::canvas::render_canvas_layer;
use crate::ui::controls::{
    render_bottom_dock, render_next_nav_arrow, render_prev_nav_arrow, render_toast,
};
use crate::ui::info_panel::render_info_panel;
use crate::ui::theme::ViewerPalette;
use crate::ui::titlebar::{render_sort_menu, render_titlebar};
use crate::windows_integration::tray::TrayHandle;
use crate::windows_integration::{self, AsyncReceiver, AsyncSender, IpcCommand};

/// Carries T=0ms parallel pre-decode & directory scan channels spawned in `main()`.
pub struct StartupPreload {
    pub path: PathBuf,
    pub key: LoadKey,
    pub decoded_rx: AsyncReceiver<Result<LoadedImage, String>>,
    pub nav_rx: AsyncReceiver<FolderNavigator>,
}

pub struct ImageViewer {
    focus_handle: FocusHandle,
    config: AppConfig,

    pub navigator: FolderNavigator,
    cache: ImageCache,
    inflight_budget: InflightBudget,
    loader: LoadCoordinator<LoadedImage>,
    prefetch_tasks: HashMap<PathBuf, Task<()>>,

    pub active_image: Option<LoadedImage>,
    pub active_render: Option<Arc<RenderImage>>,
    transformed_render: Option<Arc<RenderImage>>,

    pub transform_tracker: TransformTracker,
    pub viewport: ViewportState,
    pub current_frame: usize,
    pub animation_playing: bool,

    pub theme_mode: ThemeMode,
    pub show_checkerboard: bool,
    pub show_info_panel: bool,
    pub show_sort_menu: bool,
    pub fast_standby: bool,

    hwnd: Option<isize>,
    is_hidden: bool,
    pub blank_for_standby: bool,
    pending_reveal: bool,
    visual_revision: u64,
    rendered_revision: Arc<AtomicU64>,
    window_vis_seq: u64,
    force_quit: bool,
    ipc_tx: Option<AsyncSender<IpcCommand>>,
    tray_handle: Option<TrayHandle>,

    pub session: DisplaySession,
    pub show_loading_badge: bool,
    pub toast_message: Option<String>,

    pub is_dragging: bool,
    drag_last_pos: Option<Point<Pixels>>,
    canvas_bounds: Bounds<Pixels>,

    pub chrome_visible: bool,
    chrome_hovered: bool,

    dir_scan_generation: u64,
    dir_scan_task: Option<Task<()>>,
    load_task: Option<Task<()>>,
    loading_badge_task: Option<Task<()>>,
    transform_task: Option<Task<()>>,
    animation_task: Option<Task<()>>,
    idle_task: Option<Task<()>>,
    toast_task: Option<Task<()>>,
    reveal_fallback_task: Option<Task<()>>,
    window_vis_task: Option<Task<()>>,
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
        preload: Option<StartupPreload>,
        inflight_budget: InflightBudget,
        ipc_channel: Option<(AsyncSender<IpcCommand>, AsyncReceiver<IpcCommand>)>,
        config: AppConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let hwnd = windows_integration::extract_win32_hwnd(window);
        let theme_mode = config.theme_mode();
        let show_checkerboard = config.show_checkerboard;
        let show_info_panel = config.show_info_panel;
        let fast_standby = config.fast_standby;

        let (ipc_tx, ipc_rx) = match ipc_channel {
            Some((tx, rx)) => (Some(tx), Some(rx)),
            None => (None, None),
        };
        let tray_handle = if fast_standby {
            ipc_tx.as_ref().map(|tx| TrayHandle::spawn(tx.clone()))
        } else {
            None
        };

        let mut viewer = Self {
            focus_handle,
            config,
            navigator: FolderNavigator::default(),
            cache: ImageCache::default(),
            inflight_budget,
            loader: LoadCoordinator::default(),
            prefetch_tasks: HashMap::new(),
            active_image: None,
            active_render: None,
            transformed_render: None,
            transform_tracker: TransformTracker::default(),
            viewport: ViewportState::default(),
            current_frame: 0,
            animation_playing: true,
            theme_mode,
            show_checkerboard,
            show_info_panel,
            show_sort_menu: false,
            fast_standby,
            hwnd,
            is_hidden: false,
            blank_for_standby: false,
            pending_reveal: false,
            visual_revision: 0,
            rendered_revision: Arc::new(AtomicU64::new(0)),
            window_vis_seq: 0,
            force_quit: false,
            ipc_tx,
            tray_handle,
            session: DisplaySession::default(),
            show_loading_badge: false,
            toast_message: None,
            is_dragging: false,
            drag_last_pos: None,
            canvas_bounds: Bounds::default(),
            chrome_visible: true,
            chrome_hovered: false,
            dir_scan_generation: 0,
            dir_scan_task: None,
            load_task: None,
            loading_badge_task: None,
            transform_task: None,
            animation_task: None,
            idle_task: None,
            toast_task: None,
            reveal_fallback_task: None,
            window_vis_task: None,
            _ipc_task: None,
        };

        if let Some(rx) = ipc_rx {
            viewer.start_ipc_listener(rx, window, cx);
        }

        if let Some(pre) = preload {
            viewer.attach_startup_preload(pre, window, cx);
        } else if let Some(path) = initial_path {
            viewer.open_path(&path, window, cx);
        }

        viewer
    }

    fn attach_startup_preload(
        &mut self,
        preload: StartupPreload,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = preload.path;
        let key = preload.key;
        let parent_dir = path.parent().map(Path::to_path_buf);

        self.navigator = FolderNavigator {
            directory: parent_dir.clone(),
            entries: vec![path.clone()],
            current_index: Some(0),
            sort_options: parent_dir
                .as_deref()
                .map(|d| self.config.sort_for_directory(d))
                .unwrap_or_default(),
            synced_from_explorer: false,
        };
        let _ = self.loader.set_directory(parent_dir.as_deref());

        let generation = self.session.begin_load(path.clone());

        if let Some(decode_result) = preload.decoded_rx.try_recv() {
            crate::startup_prof::mark("preload_decode_ready_frame1");
            match decode_result {
                Ok(loaded) => {
                    let evicted = self.cache.insert(key, loaded.clone());
                    for old in evicted {
                        cx.drop_image(old, Some(window));
                    }
                    if self
                        .session
                        .finish_load_ok(generation, path.clone(), loaded.base_render.id)
                    {
                        self.apply_loaded_image(loaded, window, cx);
                    }
                }
                Err(err) => {
                    let _ = self.session.finish_load_err(generation, err);
                }
            }
        } else {
            let decoded_rx = preload.decoded_rx;
            let path_for_task = path.clone();
            self.load_task = Some(cx.spawn_in(window, async move |this, cx| {
                let Some(decode_result) = decoded_rx.recv().await else {
                    return;
                };
                let _ = this.update_in(cx, |viewer, window, cx| {
                    if viewer.session.load_generation != generation {
                        return;
                    }
                    match decode_result {
                        Ok(loaded) => {
                            let evicted = viewer.cache.insert(key, loaded.clone());
                            for old in evicted {
                                let keep = viewer
                                    .active_render
                                    .as_ref()
                                    .is_some_and(|cur| cur.id == old.id);
                                if !keep {
                                    cx.drop_image(old, Some(window));
                                }
                            }
                            if viewer.session.finish_load_ok(
                                generation,
                                path_for_task,
                                loaded.base_render.id,
                            ) {
                                viewer.apply_loaded_image(loaded, window, cx);
                                viewer.schedule_prefetch(window, cx);
                            }
                        }
                        Err(err) => {
                            if viewer.session.finish_load_err(generation, err) {
                                viewer.active_image = None;
                                viewer.active_render = None;
                                cx.notify();
                            }
                        }
                    }
                });
            }));
        }

        self.dir_scan_generation = self.dir_scan_generation.wrapping_add(1);
        let scan_gen = self.dir_scan_generation;
        if let Some(nav) = preload.nav_rx.try_recv() {
            crate::startup_prof::mark("preload_dir_ready_frame1");
            self.apply_async_navigator(nav, scan_gen, window, cx);
        } else {
            let nav_rx = preload.nav_rx;
            self.dir_scan_task = Some(cx.spawn_in(window, async move |this, cx| {
                let Some(nav) = nav_rx.recv().await else {
                    return;
                };
                let _ = this.update_in(cx, |viewer, window, cx| {
                    viewer.apply_async_navigator(nav, scan_gen, window, cx);
                });
            }));
        }
    }

    fn apply_async_navigator(
        &mut self,
        mut nav: FolderNavigator,
        scan_gen: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if scan_gen != self.dir_scan_generation {
            return;
        }
        if let Some(anchor) = self
            .session
            .requested_path
            .as_deref()
            .or(self.session.displayed_path.as_deref())
        {
            if let Some(pos) = nav.entries.iter().position(|p| paths_equal(p, anchor)) {
                nav.current_index = Some(pos);
            }
        }
        self.navigator = nav;
        if self
            .loader
            .set_directory(self.navigator.directory.as_deref())
        {
            self.prefetch_tasks.clear();
        }
        self.schedule_prefetch(window, cx);
        cx.notify();
    }

    fn start_ipc_listener(
        &mut self,
        rx: AsyncReceiver<IpcCommand>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self._ipc_task = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(mut cmd) = rx.recv().await {
                while let Some(next) = rx.try_recv() {
                    if matches!(cmd, IpcCommand::Quit) {
                        break;
                    }
                    cmd = next;
                }
                let ok = this.update_in(cx, |viewer, window, cx| match cmd {
                    IpcCommand::Open(path) => {
                        crate::startup_prof::mark("ipc_open_received");
                        viewer.window_vis_seq = viewer.window_vis_seq.wrapping_add(1);
                        viewer.window_vis_task = None;
                        viewer.blank_for_standby = false;
                        viewer.pending_reveal = true;
                        viewer.open_path(&path, window, cx);
                        if viewer.pending_reveal {
                            viewer.schedule_reveal_fallback(window, cx);
                        }
                    }
                    IpcCommand::Show => {
                        viewer.blank_for_standby = false;
                        viewer.pending_reveal = true;
                        let target_rev = viewer.bump_visual_revision();
                        cx.notify();
                        window.refresh();
                        viewer.schedule_reveal_after_paint(target_rev, window, cx);
                    }
                    IpcCommand::Quit => {
                        viewer.quit_completely(window, cx);
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        }));
    }

    fn bump_visual_revision(&mut self) -> u64 {
        self.visual_revision = self.visual_revision.wrapping_add(1).max(1);
        self.visual_revision
    }

    fn schedule_reveal_fallback(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.reveal_fallback_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                if viewer.pending_reveal || viewer.is_hidden {
                    viewer.blank_for_standby = false;
                    if viewer.session.is_loading {
                        viewer.show_loading_badge = true;
                    }
                    let target_rev = viewer.bump_visual_revision();
                    cx.notify();
                    window.refresh();
                    viewer.schedule_reveal_after_paint(target_rev, window, cx);
                }
            });
        }));
    }

    /// Presents the freshly updated frame into the D3D11/DComposition surface (offscreen while
    /// cloaked if currently hidden or minimized) BEFORE uncloaking and activating the window.
    /// This runs outside GPUI's `App` RefCell borrow so synchronous `WM_SHOWWINDOW` / `WM_PAINT`
    /// redraws actually draw and present immediately, guaranteeing zero stale-image flash.
    fn schedule_reveal_after_paint(
        &mut self,
        target_rev: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_fallback_task = None;
        self.window_vis_seq = self.window_vis_seq.wrapping_add(1);
        let my_seq = self.window_vis_seq;
        let Some(hwnd) = self.hwnd else {
            self.is_hidden = false;
            self.pending_reveal = false;
            window.activate_window();
            window.refresh();
            return;
        };
        let was_hidden = self.is_hidden;
        let rendered_rev = self.rendered_revision.clone();
        window.refresh();

        self.window_vis_task = Some(cx.spawn_in(window, async move |this, cx| {
            let needs_show = was_hidden || windows_integration::is_iconic_hwnd(hwnd);
            if needs_show {
                windows_integration::set_window_cloaked(hwnd, true);
                windows_integration::show_window_hwnd_no_activate(hwnd);
            }

            if rendered_rev.load(Ordering::Acquire) < target_rev {
                windows_integration::force_redraw_window_now(hwnd);
            }
            for _ in 0..30 {
                if rendered_rev.load(Ordering::Acquire) >= target_rev {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(4))
                    .await;
                let still_current = this
                    .update(cx, |viewer, _| viewer.window_vis_seq == my_seq)
                    .unwrap_or(false);
                if !still_current {
                    return;
                }
                windows_integration::force_redraw_window_now(hwnd);
            }

            // Wait one DWM composition cycle so the committed DComposition surface is latched
            // before uncloaking or bringing the window to foreground.
            cx.background_executor()
                .spawn(async {
                    windows_integration::dwm_flush();
                })
                .await;

            let still_current = this
                .update(cx, |viewer, _| viewer.window_vis_seq == my_seq)
                .unwrap_or(false);
            if !still_current {
                return;
            }

            windows_integration::set_window_cloaked(hwnd, false);
            if needs_show {
                crate::startup_prof::mark("warm_window_shown");
            }

            let _ = this.update_in(cx, |viewer, window, _| {
                if viewer.window_vis_seq == my_seq {
                    viewer.is_hidden = false;
                    viewer.pending_reveal = false;
                    viewer.reveal_fallback_task = None;
                    window.activate_window();
                }
            });
        }));
    }

    pub fn handle_window_should_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.force_quit || !self.fast_standby || self.hwnd.is_none() || self.ipc_tx.is_none() {
            if let Some(hwnd) = self.hwnd {
                windows_integration::set_window_cloaked(hwnd, false);
            }
            self.tray_handle = None;
            return true;
        }

        if window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        self.dir_scan_generation = self.dir_scan_generation.wrapping_add(1);
        self.dir_scan_task = None;
        self.reveal_fallback_task = None;
        self.loading_badge_task = None;
        self.show_loading_badge = false;
        self.pending_reveal = false;
        self.blank_for_standby = true;
        self.is_hidden = true;
        self.window_vis_seq = self.window_vis_seq.wrapping_add(1);
        let my_seq = self.window_vis_seq;

        // Immediately cloak so the window vanishes in <1ms without DWM flicker,
        // then render one clean blank frame into the swapchain before SW_HIDE so the
        // previous image can never linger in GPU frontbuffers on the next wake.
        if let Some(hwnd) = self.hwnd {
            windows_integration::set_window_cloaked(hwnd, true);
        }

        let active_render = self.active_render.take();
        self.clear_active_view(window, cx);
        let mut dropped_active = false;
        for old in self.cache.clear() {
            if active_render.as_ref().is_some_and(|a| a.id == old.id) {
                dropped_active = true;
            }
            cx.drop_image(old, Some(window));
        }
        if let Some(active) = active_render {
            if !dropped_active {
                cx.drop_image(active, Some(window));
            }
        }
        window.set_window_title("Lumina Image Viewer");
        let blank_rev = self.bump_visual_revision();
        cx.notify();
        window.refresh();

        if let Some(hwnd) = self.hwnd {
            let rendered_rev = self.rendered_revision.clone();
            self.window_vis_task = Some(cx.spawn_in(window, async move |this, cx| {
                windows_integration::force_redraw_window_now(hwnd);
                for _ in 0..10 {
                    if rendered_rev.load(Ordering::Acquire) >= blank_rev {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(4))
                        .await;
                    let still_hiding = this
                        .update(cx, |viewer, _| {
                            viewer.window_vis_seq == my_seq && viewer.is_hidden
                        })
                        .unwrap_or(false);
                    if !still_hiding {
                        return;
                    }
                    windows_integration::force_redraw_window_now(hwnd);
                }

                let still_hiding = this
                    .update(cx, |viewer, _| {
                        viewer.window_vis_seq == my_seq && viewer.is_hidden
                    })
                    .unwrap_or(false);
                if still_hiding {
                    windows_integration::hide_window_hwnd(hwnd);
                    windows_integration::set_window_cloaked(hwnd, false);
                }
            }));
        }
        false
    }

    pub fn request_close_or_hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.handle_window_should_close(window, cx) {
            window.remove_window();
        }
    }

    pub fn quit_completely(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.force_quit = true;
        self.window_vis_seq = self.window_vis_seq.wrapping_add(1);
        self.window_vis_task = None;
        self.reveal_fallback_task = None;
        if let Some(hwnd) = self.hwnd {
            windows_integration::set_window_cloaked(hwnd, false);
        }
        self.tray_handle = None;
        self.clear_active_view(window, cx);
        for old in self.cache.clear() {
            cx.drop_image(old, Some(window));
        }
        window.remove_window();
        cx.quit();
    }

    pub fn toggle_fast_standby(&mut self, cx: &mut Context<Self>) {
        self.fast_standby = !self.fast_standby;
        self.config.fast_standby = self.fast_standby;
        self.config.save();
        if self.fast_standby {
            if self.tray_handle.is_none() {
                if let Some(tx) = self.ipc_tx.as_ref() {
                    self.tray_handle = Some(TrayHandle::spawn(tx.clone()));
                }
            }
            self.show_toast("⚡ 秒开常驻：开启（关闭窗口缩入托盘，Ctrl+Q 彻底退出）", cx);
        } else {
            self.tray_handle = None;
            self.show_toast("⚡ 秒开常驻：关闭（关闭窗口将直接退出程序）", cx);
        }
        cx.notify();
    }

    pub fn desired_transform(&self) -> TransformState {
        self.transform_tracker.desired
    }

    pub fn applied_transform(&self) -> TransformState {
        self.transform_tracker.applied
    }

    pub fn actionable_displayed_path(&self) -> Option<&Path> {
        if self.active_image.is_none() {
            return None;
        }
        self.session
            .actionable_displayed_path(self.navigator.current().map(PathBuf::as_path))
    }

    pub fn mark_paint_succeeded(&mut self, image_id: gpui::ImageId, cx: &mut Context<Self>) {
        if self.session.mark_paint_succeeded(image_id) {
            cx.notify();
        }
    }

    pub fn report_paint_error_once(
        &mut self,
        image_id: gpui::ImageId,
        error: String,
        cx: &mut Context<Self>,
    ) {
        if self.session.mark_paint_failed(image_id, error) {
            cx.notify();
        }
    }

    fn clear_active_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session.clear_view();
        self.loader.invalidate_prefetches();
        self.prefetch_tasks.clear();
        self.transform_tracker.reset();
        self.load_task = None;
        self.transform_task = None;
        self.animation_task = None;
        if let Some(old_tx) = self.transformed_render.take() {
            cx.drop_image(old_tx, Some(window));
        }
        self.active_image = None;
        self.active_render = None;
    }

    pub fn open_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let normalized = strip_verbatim_prefix(&resolved);

        let dir_for_sort = if normalized.is_dir() {
            normalized.clone()
        } else {
            normalized
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        };
        let sort_opts = self.config.sort_for_directory(&dir_for_sort);

        if normalized.is_file() {
            let same_dir = self
                .navigator
                .directory
                .as_deref()
                .is_some_and(|d| paths_equal(d, &dir_for_sort));

            if same_dir {
                if let Some(pos) = self
                    .navigator
                    .entries
                    .iter()
                    .position(|p| paths_equal(p, &normalized))
                {
                    self.navigator.current_index = Some(pos);
                } else {
                    self.navigator.entries.push(normalized.clone());
                    self.navigator.current_index = Some(self.navigator.entries.len() - 1);
                }
            } else {
                self.navigator = FolderNavigator {
                    directory: Some(dir_for_sort.clone()),
                    entries: vec![normalized.clone()],
                    current_index: Some(0),
                    sort_options: sort_opts,
                    synced_from_explorer: false,
                };
                if self.loader.set_directory(Some(&dir_for_sort)) {
                    self.prefetch_tasks.clear();
                }
            }

            self.load_image(normalized.clone(), window, cx);

            self.dir_scan_generation = self.dir_scan_generation.wrapping_add(1);
            let scan_gen = self.dir_scan_generation;
            let scan_path = normalized;
            self.dir_scan_task = Some(cx.spawn_in(window, async move |this, cx| {
                let nav = cx
                    .background_executor()
                    .spawn(async move {
                        let mut nav = FolderNavigator::default();
                        let _ = nav.open_path_with_sort(&scan_path, sort_opts);
                        nav
                    })
                    .await;
                let _ = this.update_in(cx, |viewer, window, cx| {
                    viewer.apply_async_navigator(nav, scan_gen, window, cx);
                });
            }));
            return;
        }

        self.dir_scan_generation = self.dir_scan_generation.wrapping_add(1);
        let scan_gen = self.dir_scan_generation;
        let scan_dir = normalized;
        self.dir_scan_task = Some(cx.spawn_in(window, async move |this, cx| {
            let (nav, first_target) = cx
                .background_executor()
                .spawn(async move {
                    let mut nav = FolderNavigator::default();
                    let first = nav.open_path_with_sort(&scan_dir, sort_opts);
                    (nav, first)
                })
                .await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                if scan_gen != viewer.dir_scan_generation {
                    return;
                }
                if let Some(target) = first_target {
                    viewer.navigator = nav;
                    if viewer
                        .loader
                        .set_directory(viewer.navigator.directory.as_deref())
                    {
                        viewer.prefetch_tasks.clear();
                    }
                    viewer.load_image(target, window, cx);
                } else {
                    viewer.clear_active_view(window, cx);
                    viewer.blank_for_standby = false;
                    viewer.session.load_error = Some(format!(
                        "未在 {} 中找到可支持的图片文件",
                        nav.directory
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    ));
                    window.set_window_title("Lumina Image Viewer");
                    let target_rev = viewer.bump_visual_revision();
                    cx.notify();
                    if viewer.is_hidden || viewer.pending_reveal {
                        viewer.schedule_reveal_after_paint(target_rev, window, cx);
                    }
                }
            });
        }));
    }

    pub fn toggle_sort_menu(&mut self, cx: &mut Context<Self>) {
        self.show_sort_menu = !self.show_sort_menu;
        if self.show_sort_menu {
            self.chrome_visible = true;
        }
        cx.notify();
    }

    fn update_sort_options(&mut self, opts: SortOptions, window: &Window, cx: &mut Context<Self>) {
        self.navigator.apply_sort(opts);
        if let Some(dir) = self.navigator.directory.clone() {
            self.config.set_sort_for_directory(&dir, opts);
        } else {
            self.config.default_sort = opts;
            self.config.save();
        }
        let label = opts.short_label(self.navigator.synced_from_explorer);
        self.show_toast(format!("排序已更新：{label}"), cx);
        self.schedule_prefetch(window, cx);
        cx.notify();
    }

    pub fn set_sort_field(&mut self, field: SortField, window: &Window, cx: &mut Context<Self>) {
        let mut opts = self.navigator.sort_options;
        opts.field = field;
        if self.navigator.synced_from_explorer {
            opts.sync_explorer = false;
        }
        self.update_sort_options(opts, window, cx);
    }

    pub fn set_sort_direction(
        &mut self,
        direction: SortDirection,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let mut opts = self.navigator.sort_options;
        opts.direction = direction;
        if self.navigator.synced_from_explorer {
            opts.sync_explorer = false;
        }
        self.update_sort_options(opts, window, cx);
    }

    pub fn set_group_by_date(
        &mut self,
        group_by_date: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let mut opts = self.navigator.sort_options;
        opts.group_by_date = group_by_date;
        if self.navigator.synced_from_explorer {
            opts.sync_explorer = false;
        }
        self.update_sort_options(opts, window, cx);
    }

    pub fn toggle_sync_explorer(&mut self, window: &Window, cx: &mut Context<Self>) {
        let mut opts = self.navigator.sort_options;
        opts.sync_explorer = !opts.sync_explorer;
        self.update_sort_options(opts, window, cx);
    }

    fn load_image(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.session.begin_load(path.clone());
        // Cancel any in-flight transform for the previous image, but preserve the currently
        // displayed image's viewport, applied transform, and GPU texture until the new image
        // actually arrives so switching never jolts the previous image.
        self.transform_task = None;
        self.loading_badge_task = None;
        self.show_loading_badge = false;

        let key = LoadKey::from_path(path.clone());

        // Fast path: version-validated cache hit (0ms instant switch!)
        if let Some(cached) = self.cache.get_key(&key) {
            if self
                .session
                .finish_load_ok(generation, path, cached.base_render.id)
            {
                self.apply_loaded_image(cached, window, cx);
                self.schedule_prefetch(window, cx);
            }
            return;
        }

        // Only reveal the subtle loading badge if decoding takes longer than 120ms,
        // preventing distracting 1-frame badge flashes on fast local switches.
        if self.active_image.is_some() {
            self.loading_badge_task = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.session.load_generation == generation && viewer.session.is_loading {
                        viewer.show_loading_badge = true;
                        cx.notify();
                    }
                });
            }));
        } else {
            cx.notify();
        }

        let budget_tracker = self.inflight_budget.clone();
        let (handle, joined_prefetch) =
            match self.loader.acquire(key.clone(), DecodeRole::Foreground) {
                AcquireJob::Joined {
                    handle,
                    promoted_to_foreground,
                } => (handle, promoted_to_foreground),
                AcquireJob::Spawn {
                    handle, completer, ..
                } => {
                    let target_path = path.clone();
                    let bg_budget = budget_tracker.clone();
                    cx.background_executor()
                        .spawn(async move {
                            let cfg = bg_budget.config();
                            let est = estimate_decoded_frame_bytes(&target_path)
                                .min(cfg.max_single_image_bytes);
                            run_foreground_job(bg_budget, est, completer, move || {
                                LoadedImage::load_from_path_with_budget(
                                    &target_path,
                                    &cfg,
                                    DecodeRole::Foreground,
                                )
                            })
                            .await;
                        })
                        .detach();
                    (handle, false)
                }
            };

        let key_for_task = key.clone();
        self.load_task = Some(cx.spawn_in(window, async move |this, cx| {
            let mut decode_result = handle.await;

            // If we joined a prefetch that intentionally skipped an oversized image/animation,
            // fall back cleanly to a full-budget foreground decode under strict permit admission.
            if joined_prefetch
                && matches!(&decode_result, Err(e) if e.starts_with(PREFETCH_BUDGET_SKIP_PREFIX))
            {
                let retry_path = path.clone();
                let cfg = budget_tracker.config();
                let est =
                    cx.background_executor()
                        .spawn({
                            let p = retry_path.clone();
                            async move {
                                estimate_decoded_frame_bytes(&p).min(cfg.max_single_image_bytes)
                            }
                        })
                        .await;
                // Wait asynchronously for a real foreground permit (cancels cleanly if load_task
                // is dropped before a permit opens, never entering the decoder without a permit).
                let permit = budget_tracker.acquire_foreground_async(est).await;
                decode_result = cx
                    .background_executor()
                    .spawn(async move {
                        let _permit = permit;
                        LoadedImage::load_from_path_with_budget(
                            &retry_path,
                            &cfg,
                            DecodeRole::Foreground,
                        )
                    })
                    .await;
            }

            let _ = this.update_in(cx, |viewer, window, cx| {
                if viewer.session.load_generation != generation {
                    return;
                }
                match decode_result {
                    Ok(loaded) => {
                        let evicted = viewer.cache.insert(key_for_task.clone(), loaded.clone());
                        for old in evicted {
                            let keep = viewer
                                .active_render
                                .as_ref()
                                .is_some_and(|cur| cur.id == old.id);
                            if !keep {
                                cx.drop_image(old, Some(window));
                            }
                        }
                        if viewer
                            .session
                            .finish_load_ok(generation, path, loaded.base_render.id)
                        {
                            viewer.apply_loaded_image(loaded, window, cx);
                            viewer.schedule_prefetch(window, cx);
                        }
                    }
                    Err(err) => {
                        let clean_err = err
                            .strip_prefix(PREFETCH_BUDGET_SKIP_PREFIX)
                            .unwrap_or(&err)
                            .to_string();
                        if viewer.session.finish_load_err(generation, clean_err) {
                            viewer.loading_badge_task = None;
                            viewer.show_loading_badge = false;
                            viewer.blank_for_standby = false;
                            viewer.transform_tracker.reset();
                            viewer.transform_task = None;
                            viewer.animation_task = None;
                            if let Some(old_tx) = viewer.transformed_render.take() {
                                cx.drop_image(old_tx, Some(window));
                            }
                            viewer.active_image = None;
                            viewer.active_render = None;
                            let target_rev = viewer.bump_visual_revision();
                            cx.notify();
                            if viewer.is_hidden || viewer.pending_reveal {
                                viewer.schedule_reveal_after_paint(target_rev, window, cx);
                            }
                        }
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
        let title = format!("{} — Lumina", loaded.metadata.file_name);
        window.set_window_title(&title);
        crate::startup_prof::mark("apply_loaded_image_done");

        // Atomically reset per-image state at the exact frame the new image swaps in.
        self.loading_badge_task = None;
        self.show_loading_badge = false;
        self.blank_for_standby = false;
        self.transform_tracker.reset();
        self.transform_task = None;
        self.viewport = ViewportState::default();
        self.current_frame = 0;
        self.animation_playing = true;
        self.animation_task = None;
        if let Some(old_tx) = self.transformed_render.take() {
            cx.drop_image(old_tx, Some(window));
        }

        let is_animated = loaded.metadata.is_animated;
        let preview_note = loaded.metadata.preview_note.clone();
        let meta = &loaded.metadata;
        self.sync_fit_for_dimensions(meta.width, meta.height);

        self.session.set_active_render_id(loaded.base_render.id);
        self.active_render = Some(loaded.base_render.clone());
        self.active_image = Some(loaded);

        if is_animated {
            self.start_animation_loop(window, cx);
        }
        if let Some(note) = preview_note {
            self.show_toast(note, cx);
        }

        let target_rev = self.bump_visual_revision();
        self.bump_chrome_activity(window, cx);
        cx.notify();

        if self.is_hidden || self.pending_reveal {
            self.schedule_reveal_after_paint(target_rev, window, cx);
        }
    }

    fn schedule_prefetch(&mut self, window: &Window, cx: &mut Context<Self>) {
        let targets = self.navigator.prefetch_targets();
        let cfg = self.inflight_budget.config();
        let current_epoch = self.loader.directory_epoch();

        for target in targets {
            if self.prefetch_tasks.len() >= cfg.max_concurrent_prefetches {
                break;
            }
            // Pure in-memory deduplication on UI thread — ZERO synchronous fs::metadata or
            // file-header reads! Slow HDD/network probing runs exclusively in bounded background tasks.
            if self.prefetch_tasks.contains_key(&target)
                || self.loader.has_inflight_path(&target)
                || self.cache.contains_path(&target)
            {
                continue;
            }

            let coord_handle = self.loader.prefetch_handle();
            let bg_budget = self.inflight_budget.clone();
            let path_for_bg = target.clone();
            let path_for_key = target.clone();
            let task = cx.spawn_in(window, async move |this, cx| {
                let outcome = cx
                    .background_executor()
                    .spawn(async move {
                        run_prefetched_probe_and_decode(
                            &coord_handle,
                            &bg_budget,
                            current_epoch,
                            || {
                                let key = LoadKey::from_path(path_for_bg.clone());
                                let est = estimate_decoded_frame_bytes(&key.path);
                                (key, est)
                            },
                            |key| {
                                LoadedImage::load_from_path_with_budget(
                                    &key.path,
                                    &cfg,
                                    DecodeRole::Prefetch,
                                )
                            },
                        )
                    })
                    .await;

                let _ = this.update_in(cx, |viewer, window, cx| {
                    viewer.prefetch_tasks.remove(&path_for_key);
                    // Fence by directory epoch: stale prefetches from previous directories are
                    // discarded and NEVER allowed to evict entries from the active directory.
                    if !viewer.loader.should_commit_prefetch(current_epoch) {
                        return;
                    }
                    if let Some((key, Ok(loaded))) = outcome {
                        if !viewer.cache.contains_key(&key) {
                            let evicted = viewer.cache.insert(key, loaded);
                            for old in evicted {
                                let keep = viewer
                                    .active_render
                                    .as_ref()
                                    .is_some_and(|cur| cur.id == old.id);
                                if !keep {
                                    cx.drop_image(old, Some(window));
                                }
                            }
                        }
                    }
                });
            });
            self.prefetch_tasks.insert(target, task);
        }
    }

    fn start_animation_loop(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.animation_task = None;
        let Some(active) = self.active_image.as_ref() else {
            return;
        };
        if !active.metadata.is_animated || !self.animation_playing {
            return;
        }
        let generation = self.session.load_generation;
        self.animation_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let delay_ms = this
                    .read_with(cx, |viewer, _| {
                        if !viewer.animation_playing || viewer.session.load_generation != generation
                        {
                            return None;
                        }
                        viewer
                            .active_image
                            .as_ref()
                            .and_then(|img| img.frame_delays_ms.get(viewer.current_frame))
                            .map(|&d| d.max(16))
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
                        if !viewer.animation_playing || viewer.session.load_generation != generation
                        {
                            return false;
                        }
                        if let Some(img) = viewer.active_image.as_ref() {
                            let count = img.frame_delays_ms.len();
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

    fn request_transform_change(
        &mut self,
        new_transform: TransformState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((base_render, delays, w, h)) = self.active_image.as_ref().map(|a| {
            (
                a.base_render.clone(),
                a.frame_delays_ms.clone(),
                a.metadata.width,
                a.metadata.height,
            )
        }) else {
            return;
        };
        let ticket = match self.transform_tracker.request_checked(
            &self.session,
            self.navigator.current().map(PathBuf::as_path),
            base_render.id,
            new_transform,
        ) {
            Err(_) => return,
            Ok(None) => {
                self.transform_task = None;
                if let Some(old_tx) = self.transformed_render.take() {
                    cx.drop_image(old_tx, Some(window));
                }
                self.session.set_active_render_id(base_render.id);
                self.active_render = Some(base_render);
                if self.viewport.fit_mode == FitMode::FitToWindow {
                    self.sync_fit_for_dimensions(w, h);
                }
                cx.notify();
                return;
            }
            Ok(Some(ticket)) => ticket,
        };

        cx.notify();

        self.transform_task = Some(cx.spawn_in(window, async move |this, cx| {
            let new_render =
                cx.background_executor()
                    .spawn(async move {
                        build_transformed_render(&base_render, &delays, ticket.transform)
                    })
                    .await;

            let _ = this.update_in(cx, |viewer, window, cx| {
                if !viewer.transform_tracker.commit(
                    ticket,
                    viewer.session.load_generation,
                    viewer.session.displayed_base_image_id,
                ) {
                    cx.drop_image(new_render, Some(window));
                    return;
                }
                if let Some(old_tx) = viewer.transformed_render.take() {
                    cx.drop_image(old_tx, Some(window));
                }
                viewer.session.set_active_render_id(new_render.id);
                viewer.active_render = Some(new_render.clone());
                viewer.transformed_render = Some(new_render);
                if let Some(active) = viewer.active_image.as_ref() {
                    let meta = &active.metadata;
                    let (eff_w, eff_h) = viewer
                        .applied_transform()
                        .effective_dimensions(meta.width, meta.height);
                    if viewer.viewport.fit_mode == FitMode::FitToWindow {
                        viewer.sync_fit_for_dimensions(eff_w, eff_h);
                    }
                }
                cx.notify();
            });
        }));
    }

    pub fn update_canvas_bounds(&mut self, bounds: Bounds<Pixels>) {
        self.canvas_bounds = bounds;
        if self.viewport.fit_mode == FitMode::FitToWindow {
            if let Some(active) = self.active_image.as_ref() {
                let meta = &active.metadata;
                let (eff_w, eff_h) = self
                    .applied_transform()
                    .effective_dimensions(meta.width, meta.height);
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
            let meta = &active.metadata;
            let (eff_w, eff_h) = self
                .applied_transform()
                .effective_dimensions(meta.width, meta.height);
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
            let mut next = self.desired_transform();
            next.rotation = next.rotation.rotate_cw();
            self.request_transform_change(next, window, cx);
        }
    }

    pub fn rotate_ccw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_image.is_some() {
            let mut next = self.desired_transform();
            next.rotation = next.rotation.rotate_ccw();
            self.request_transform_change(next, window, cx);
        }
    }

    pub fn flip_horizontal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_image.is_some() {
            let mut next = self.desired_transform();
            next.flip_h = !next.flip_h;
            self.request_transform_change(next, window, cx);
        }
    }

    pub fn flip_vertical(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_image.is_some() {
            let mut next = self.desired_transform();
            next.flip_v = !next.flip_v;
            self.request_transform_change(next, window, cx);
        }
    }

    pub fn toggle_animation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active) = self.active_image.as_ref() {
            if active.metadata.is_animated {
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
                let meta = &active.metadata;
                let (eff_w, eff_h) = self
                    .applied_transform()
                    .effective_dimensions(meta.width, meta.height);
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
        if self.actionable_displayed_path().is_none() {
            return;
        }
        let Some(active) = self.active_image.as_ref() else {
            return;
        };
        let Some((w, h, rgba)) = extract_frame_rgba(
            &active.base_render,
            self.current_frame,
            self.desired_transform(),
        ) else {
            return;
        };
        match windows_integration::copy_image_to_clipboard(w as usize, h as usize, &rgba) {
            Ok(()) => self.show_toast("已复制图片到剪贴板", cx),
            Err(e) => self.show_toast(e, cx),
        }
    }

    pub fn copy_current_path(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.actionable_displayed_path().map(Path::to_path_buf) else {
            return;
        };
        match windows_integration::copy_text_to_clipboard(&path.display().to_string()) {
            Ok(()) => self.show_toast("已复制文件路径", cx),
            Err(e) => self.show_toast(e, cx),
        }
    }

    pub fn reveal_in_explorer(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.actionable_displayed_path().map(Path::to_path_buf) else {
            return;
        };
        if let Err(e) = windows_integration::reveal_in_explorer(&path) {
            self.show_toast(e, cx);
        }
    }

    pub fn set_as_wallpaper(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.actionable_displayed_path().map(Path::to_path_buf) else {
            return;
        };
        match windows_integration::set_as_desktop_wallpaper(&path) {
            Ok(()) => self.show_toast("已设为 Windows 桌面壁纸", cx),
            Err(e) => self.show_toast(e, cx),
        }
    }

    pub fn open_default_apps(&mut self, cx: &mut Context<Self>) {
        match windows_integration::open_windows_default_apps() {
            Ok(()) => self.show_toast("已注册到系统打开方式，并打开默认应用设置", cx),
            Err(e) => self.show_toast(e, cx),
        }
    }

    pub fn delete_current_to_recycle_bin(
        &mut self,
        key_is_held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_image.is_none() {
            return;
        }
        match self.session.delete_displayed(
            &mut self.navigator,
            key_is_held,
            windows_integration::move_to_recycle_bin,
        ) {
            Ok(outcome) => {
                self.transform_tracker.reset();
                self.load_task = None;
                self.transform_task = None;
                self.animation_task = None;
                for old in self.cache.remove_path(&outcome.deleted_path) {
                    cx.drop_image(old, Some(window));
                }
                if let Some(old_tx) = self.transformed_render.take() {
                    cx.drop_image(old_tx, Some(window));
                }
                self.active_image = None;
                self.active_render = None;

                if let Some(next_path) = outcome.next_path {
                    self.show_toast("已移至 Windows 回收站", cx);
                    self.load_image(next_path, window, cx);
                } else {
                    window.set_window_title("Lumina Image Viewer");
                    self.show_toast("已移至回收站（当前目录已空）", cx);
                    cx.notify();
                }
            }
            Err(DeleteError::Blocked(DeleteBlockReason::KeyHeldRepeat)) => {}
            Err(DeleteError::Blocked(DeleteBlockReason::StillLoading)) => {
                self.show_toast("图片正在加载中，暂不可删除", cx);
            }
            Err(DeleteError::Blocked(DeleteBlockReason::PaintFailed)) => {
                self.show_toast("当前图片绘制失败，暂不可删除", cx);
            }
            Err(DeleteError::Blocked(_)) => {}
            Err(DeleteError::TrashFailed(e)) => self.show_toast(e, cx),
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
        if self.show_sort_menu {
            self.show_sort_menu = false;
        }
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
        if self.active_image.is_none() || self.show_info_panel || self.show_sort_menu {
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
                    && !viewer.show_sort_menu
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
        let is_held = event.is_held;

        match (ctrl, shift, key.as_str()) {
            // File & Windows actions (ignore key-repeat while held)
            (true, false, "o") if !is_held => self.open_file_dialog(window, cx),
            (true, true, "o") if !is_held => self.open_folder_dialog(window, cx),
            (true, false, "c") if !is_held => self.copy_current_image(cx),
            (true, true, "c") if !is_held => self.copy_current_path(cx),
            (true, false, "e") if !is_held => self.reveal_in_explorer(cx),
            (true, false, "r") => self.rotate_cw(window, cx),
            (true, false, "l") => self.rotate_ccw(window, cx),
            (true, false, "=") | (true, false, "+") => self.zoom_step(true, cx),
            (true, false, "-") => self.zoom_step(false, cx),
            (true, false, "0") => self.fit_to_window(window, cx),
            (true, false, "1") => self.set_actual_size(cx),
            (true, false, "w") if !is_held => self.request_close_or_hide(window, cx),
            (true, false, "q") if !is_held => self.quit_completely(window, cx),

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
            (false, false, "h") if !is_held => self.flip_horizontal(window, cx),
            (false, false, "v") if !is_held => self.flip_vertical(window, cx),

            // Animation / Reset
            (false, false, "space") if !is_held => self.toggle_animation(window, cx),

            // Fullscreen / UI Toggles
            (false, _, "f11") | (false, false, "enter") if !is_held => {
                self.toggle_fullscreen(window, cx)
            }
            (false, false, "i") if !is_held => self.toggle_info_panel(cx),
            (false, false, "s") if !is_held => self.toggle_sort_menu(cx),
            (false, false, "t") if !is_held => self.toggle_checkerboard(cx),
            (false, false, "l") if !is_held => self.toggle_theme(cx),
            (false, false, "delete") => self.delete_current_to_recycle_bin(is_held, window, cx),
            (false, _, "escape") => {
                if self.show_sort_menu {
                    self.show_sort_menu = false;
                    cx.notify();
                } else if window.is_fullscreen() {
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
        self.rendered_revision
            .store(self.visual_revision, Ordering::Release);
        let palette = ViewerPalette::for_mode(self.theme_mode);
        let show_chrome = !self.blank_for_standby
            && (self.chrome_visible
                || self.active_image.is_none()
                || self.show_info_panel
                || self.show_sort_menu);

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
            // Layer 2: Floating translucent edge navigation arrows (direct absolute children so
            // `top_1_2()` centers vertically against `lumina-root` instead of below the canvas)
            .when(
                show_chrome && self.navigator.len() > 1 && self.active_image.is_some(),
                |el| {
                    el.child(render_prev_nav_arrow(&palette, cx))
                        .child(render_next_nav_arrow(self, &palette, cx))
                },
            )
            // Layer 3: Custom borderless floating titlebar
            .when(show_chrome, |el| {
                el.child(render_titlebar(self, &palette, window, cx))
            })
            // Layer 3.5: Floating sort & group popover menu
            .when(self.show_sort_menu && self.active_image.is_some(), |el| {
                el.child(render_sort_menu(self, &palette, cx))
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
