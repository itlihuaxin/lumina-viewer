pub mod canvas;
pub mod controls;
pub mod info_panel;
pub mod theme;
pub mod titlebar;

use std::collections::HashSet;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
use std::thread;
use std::time::{Duration, Instant};

use egui::{
    Event, Key, Pos2, Rect, TextureFilter, TextureHandle, TextureId, TextureOptions,
    ViewportCommand,
};

use crate::config::AppConfig;
use crate::folder::{
    BrowseDirection, FolderNavigator, SortDirection, SortField, SortOptions, paths_equal,
    strip_verbatim_prefix,
};
use crate::image_engine::budget::{
    AcquirePermitFuture, BudgetPermit, DecodeRole, InflightBudget, PendingUploadBudget,
    PendingUploadPermit,
};
use crate::image_engine::decode::estimate_decoded_frame_bytes;
use crate::image_engine::loader::{
    AcquireJob, LatestSlot, LoadCoordinator, LoadKey, PrefetchCoordinatorHandle,
    SharedJobCompleter, SharedJobHandle, block_on_simple, run_foreground_job,
    run_prefetched_probe_and_decode,
};
use crate::image_engine::{
    GpuTextureCache, ImageCache, LoadedImage, PREFETCH_BUDGET_SKIP_PREFIX, RenderFrames,
    extract_frame_rgba,
};
use crate::model::session::{
    DeleteBlockReason, DeleteError, DisplaySession, PaintFrameKey, RenderId, TransformTracker,
};
use crate::model::{
    AnimationClock, FitMode, SmoothZoomAnim, ThemeMode, TransformState, ViewportState,
};
use crate::ui::canvas::render_canvas_layer;
use crate::ui::controls::{render_bottom_dock, render_side_nav_arrows, render_toast};
use crate::ui::info_panel::render_info_panel;
use crate::ui::theme::{ViewerPalette, apply_egui_theme};
use crate::ui::titlebar::{handle_borderless_window_resize, render_sort_menu, render_titlebar};
use crate::windows_integration::tray::TrayHandle;
use crate::windows_integration::{self, AsyncReceiver, AsyncSender, IpcCommand};

/// Result resolved off the main startup thread at T=0ms.
pub enum PreloadOutcome {
    File {
        path: PathBuf,
        key: LoadKey,
        result: Result<LoadedImage, String>,
    },
    Directory {
        nav: FolderNavigator,
        first_target: Option<PathBuf>,
    },
}

/// Carries T=0ms parallel pre-decode & post-decode directory scan channels spawned in `main()`.
pub struct StartupPreload {
    pub req_id: u64,
    pub raw_path: PathBuf,
    pub outcome_rx: AsyncReceiver<PreloadOutcome>,
    pub nav_rx: AsyncReceiver<FolderNavigator>,
}

enum ProbeTask {
    OpenPath {
        open_gen: u64,
        req_id: u64,
        raw_path: PathBuf,
        latest_open_gen: Arc<AtomicU64>,
        tx: Sender<BgEvent>,
        ctx: egui::Context,
    },
    SwitchPath {
        generation: u64,
        req_id: u64,
        path: PathBuf,
        latest_load_gen: Arc<AtomicU64>,
        tx: Sender<BgEvent>,
        ctx: egui::Context,
    },
}

/// Spawns a bounded 2-thread persistent path/version probe pool so neither `open_path` nor
/// `load_image` ever performs synchronous `fs::canonicalize` / `fs::metadata` on the UI thread,
/// while skipping superseded requests before touching disk.
fn spawn_probe_pool() -> Sender<ProbeTask> {
    let (tx, rx) = mpsc::channel::<ProbeTask>();
    let shared_rx = Arc::new(Mutex::new(rx));
    for idx in 0..2 {
        let rx_clone = shared_rx.clone();
        let _ = thread::Builder::new()
            .name(format!("lumina-probe-{idx}"))
            .spawn(move || {
                loop {
                    let task = {
                        let Ok(guard) = rx_clone.lock() else {
                            break;
                        };
                        guard.recv()
                    };
                    let Ok(task) = task else {
                        break;
                    };
                    match task {
                        ProbeTask::OpenPath {
                            open_gen,
                            req_id,
                            raw_path,
                            latest_open_gen,
                            tx,
                            ctx,
                        } => {
                            if latest_open_gen.load(AtomicOrdering::Acquire) != open_gen {
                                continue;
                            }
                            crate::startup_prof::mark_req(req_id, "path_check_start");
                            let resolved =
                                fs::canonicalize(&raw_path).unwrap_or_else(|_| raw_path.clone());
                            let normalized = strip_verbatim_prefix(&resolved);
                            let is_dir = normalized.is_dir();
                            let key = if is_dir {
                                None
                            } else {
                                Some(LoadKey::from_path(normalized.clone()))
                            };
                            crate::startup_prof::mark_req(req_id, "path_check_done");
                            if latest_open_gen.load(AtomicOrdering::Acquire) != open_gen {
                                continue;
                            }
                            let _ = tx.send(BgEvent::OpenPathProbed {
                                open_gen,
                                req_id,
                                normalized,
                                is_dir,
                                key,
                            });
                            ctx.request_repaint();
                        }
                        ProbeTask::SwitchPath {
                            generation,
                            req_id,
                            path,
                            latest_load_gen,
                            tx,
                            ctx,
                        } => {
                            if latest_load_gen.load(AtomicOrdering::Acquire) != generation {
                                continue;
                            }
                            crate::startup_prof::mark_req(req_id, "path_check_start");
                            let key = LoadKey::from_path(path.clone());
                            crate::startup_prof::mark_req(req_id, "path_check_done");
                            if latest_load_gen.load(AtomicOrdering::Acquire) != generation {
                                continue;
                            }
                            let _ = tx.send(BgEvent::SwitchPathProbed {
                                generation,
                                req_id,
                                path,
                                key,
                            });
                            ctx.request_repaint();
                        }
                    }
                }
            });
    }
    tx
}

struct ForegroundDecodeTask {
    generation: u64,
    req_id: u64,
    path: PathBuf,
    completer: SharedJobCompleter<LoadedImage>,
    budget: InflightBudget,
    latest_load_gen: Arc<AtomicU64>,
    ctx: egui::Context,
}

/// Spawns a bounded persistent foreground decode pool fed by a 1-slot latest-wins mailbox
/// (`LatestSlot`) so rapid navigation starts the first image immediately, coalesces unstarted
/// intermediate targets before header-probing or decoding, and caps actual decode concurrency.
fn spawn_foreground_decode_pool(worker_count: usize) -> LatestSlot<ForegroundDecodeTask> {
    let slot = LatestSlot::<ForegroundDecodeTask>::new();
    for idx in 0..worker_count.max(1) {
        let worker_slot = slot.clone();
        let _ = thread::Builder::new()
            .name(format!("lumina-decode-{idx}"))
            .spawn(move || {
                while let Some(task) = worker_slot.take_blocking() {
                    if task.latest_load_gen.load(AtomicOrdering::Acquire) != task.generation
                        || task.completer.is_abandoned()
                    {
                        drop(task.completer);
                        continue;
                    }
                    let cfg = task.budget.config();
                    let est =
                        estimate_decoded_frame_bytes(&task.path).min(cfg.max_single_image_bytes);
                    if task.latest_load_gen.load(AtomicOrdering::Acquire) != task.generation
                        || task.completer.is_abandoned()
                    {
                        drop(task.completer);
                        continue;
                    }
                    let path = task.path;
                    let req_id = task.req_id;
                    block_on_simple(run_foreground_job(
                        task.budget,
                        est,
                        task.completer,
                        move || {
                            LoadedImage::load_from_path_with_budget_prof(
                                &path,
                                &cfg,
                                DecodeRole::Foreground,
                                req_id,
                            )
                        },
                    ));
                    task.ctx.request_repaint();
                }
            });
    }
    slot
}

struct PrefetchTask {
    target: PathBuf,
    epoch: u64,
    coord_handle: PrefetchCoordinatorHandle<LoadedImage>,
    budget: InflightBudget,
    tx: Sender<BgEvent>,
    ctx: egui::Context,
}

/// Spawns a bounded persistent prefetch pool (capped to `max_concurrent_prefetches`, default 1)
/// fed by a latest-wins mailbox so rapid directory switches never exceed probe/decode concurrency.
fn spawn_prefetch_pool(worker_count: usize) -> LatestSlot<PrefetchTask> {
    let slot = LatestSlot::<PrefetchTask>::new();
    for idx in 0..worker_count.max(1) {
        let worker_slot = slot.clone();
        let _ = thread::Builder::new()
            .name(format!("lumina-prefetch-{idx}"))
            .spawn(move || {
                while let Some(task) = worker_slot.take_blocking() {
                    let cfg = task.budget.config();
                    let outcome = run_prefetched_probe_and_decode(
                        &task.coord_handle,
                        &task.budget,
                        task.epoch,
                        || {
                            let key = LoadKey::from_path(task.target.clone());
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
                    );
                    let _ = task.tx.send(BgEvent::PrefetchDone {
                        path: task.target,
                        epoch: task.epoch,
                        outcome,
                    });
                    task.ctx.request_repaint();
                }
            });
    }
    slot
}

const OFFLOAD_COLOR_PREP_THRESHOLD_BYTES: usize = 24 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StandbyTrimPolicy {
    Immediate,
    Delayed(Duration),
    Disabled,
}

impl StandbyTrimPolicy {
    fn from_env() -> Self {
        let Ok(raw) = std::env::var("LUMINA_STANDBY_TRIM") else {
            return Self::Delayed(Duration::from_secs(10));
        };
        let lower = raw.trim().to_ascii_lowercase();
        if lower == "immediate" {
            Self::Immediate
        } else if lower == "none" || lower == "off" || lower == "disabled" {
            Self::Disabled
        } else if let Some(ms_str) = lower.strip_prefix("delayed:") {
            let ms = ms_str.parse::<u64>().unwrap_or(10_000);
            Self::Delayed(Duration::from_millis(ms))
        } else {
            Self::Delayed(Duration::from_secs(10))
        }
    }
}

struct UploadPrepTask {
    generation: u64,
    req_id: u64,
    render: Arc<RenderFrames>,
    frame_idx: usize,
    has_alpha: bool,
    permit: PendingUploadPermit,
    latest_load_gen: Arc<AtomicU64>,
    tx: Sender<BgEvent>,
    ctx: egui::Context,
}

struct PreparedUpload {
    generation: u64,
    key: (RenderId, usize),
    image: Arc<egui::ColorImage>,
    _permit: PendingUploadPermit,
}

fn spawn_upload_prep_worker() -> Sender<UploadPrepTask> {
    let (tx, rx) = mpsc::channel::<UploadPrepTask>();
    let _ = thread::Builder::new()
        .name("lumina-tex-prep".into())
        .spawn(move || {
            while let Ok(task) = rx.recv() {
                // Generation check BEFORE converting pixels (PERF-03!)
                if task.latest_load_gen.load(AtomicOrdering::Acquire) != task.generation {
                    drop(task.permit);
                    continue;
                }
                crate::startup_prof::mark_req(task.req_id, "tex_convert_bg_start");
                let Some(color_img) = task
                    .render
                    .to_color_image_arc(task.frame_idx, task.has_alpha)
                else {
                    drop(task.permit);
                    continue;
                };
                crate::startup_prof::mark_req(task.req_id, "tex_convert_bg_done");
                // Re-check generation BEFORE queuing prepared buffer to UI thread
                if task.latest_load_gen.load(AtomicOrdering::Acquire) != task.generation {
                    drop(color_img);
                    drop(task.permit);
                    continue;
                }
                let _ = task.tx.send(BgEvent::TexturePrepared {
                    generation: task.generation,
                    req_id: task.req_id,
                    render_id: task.render.id,
                    frame_idx: task.frame_idx,
                    image: color_img,
                    permit: task.permit,
                });
                task.ctx.request_repaint();
            }
        });
    tx
}

enum BgEvent {
    OpenPathProbed {
        open_gen: u64,
        req_id: u64,
        normalized: PathBuf,
        is_dir: bool,
        key: Option<LoadKey>,
    },
    SwitchPathProbed {
        generation: u64,
        req_id: u64,
        path: PathBuf,
        key: LoadKey,
    },
    DirScanDone {
        scan_gen: u64,
        nav: FolderNavigator,
        first_target: Option<PathBuf>,
        from_directory_open: bool,
    },
    PromotedRetryEstimate {
        generation: u64,
        path: PathBuf,
        key: LoadKey,
        estimated_bytes: usize,
    },
    PromotedRetryDecoded {
        generation: u64,
        path: PathBuf,
        key: LoadKey,
        result: Result<LoadedImage, String>,
    },
    PrefetchDone {
        path: PathBuf,
        epoch: u64,
        outcome: Option<(LoadKey, Result<LoadedImage, String>)>,
    },
    TexturePrepared {
        generation: u64,
        req_id: u64,
        render_id: RenderId,
        frame_idx: usize,
        image: Arc<egui::ColorImage>,
        permit: PendingUploadPermit,
    },
    DialogPicked(PathBuf),
}

enum ActiveLoadWait {
    Preload {
        generation: u64,
        req_id: u64,
        rx: AsyncReceiver<PreloadOutcome>,
    },
    Probing {
        generation: u64,
    },
    SharedJob {
        generation: u64,
        path: PathBuf,
        key: LoadKey,
        handle: SharedJobHandle<LoadedImage>,
        joined_prefetch: bool,
    },
    PromotedRetryWaitPermit {
        generation: u64,
        path: PathBuf,
        key: LoadKey,
        permit_fut: AcquirePermitFuture,
    },
    PromotedRetryDecoding {
        generation: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StandbyPhase {
    Visible,
    /// Cloaked immediately on close; next `ui()` paints a pure blank frame into OpenGL swapchain.
    HidingBlankFrame,
    /// Blank frame has been painted & swapped; next `logic()` hides the window and uncloaks.
    HidingAfterSwap,
    /// Window is hidden in system tray standby (`Visible(false)`).
    Hidden,
    /// Waking up (from hidden, minimized, or background): waiting for decode before revealing.
    WakingDecodeWait {
        was_hidden: bool,
        started: Instant,
    },
    /// New image is ready; window is cloaked while OpenGL paints & swaps `target_rev`.
    WakingPaintCloaked {
        target_rev: u64,
        painted_once: bool,
        started: Instant,
    },
}

fn egui_repaint_waker(ctx: egui::Context) -> Waker {
    fn wake_arc(data: *const ()) {
        let arc = unsafe { Arc::from_raw(data as *const egui::Context) };
        arc.request_repaint();
    }
    fn wake_ref(data: *const ()) {
        let arc = unsafe { Arc::from_raw(data as *const egui::Context) };
        arc.request_repaint();
        std::mem::forget(arc);
    }
    fn clone_arc(data: *const ()) -> RawWaker {
        let arc = unsafe { Arc::from_raw(data as *const egui::Context) };
        let cloned = arc.clone();
        std::mem::forget(arc);
        RawWaker::new(Arc::into_raw(cloned) as *const (), &VTABLE)
    }
    fn drop_arc(data: *const ()) {
        unsafe { drop(Arc::from_raw(data as *const egui::Context)) };
    }
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_arc, wake_arc, wake_ref, drop_arc);
    let arc = Arc::new(ctx);
    unsafe { Waker::from_raw(RawWaker::new(Arc::into_raw(arc) as *const (), &VTABLE)) }
}

pub struct LuminaApp {
    config: AppConfig,

    pub navigator: FolderNavigator,
    browse_direction: BrowseDirection,
    cache: ImageCache,
    inflight_budget: InflightBudget,
    loader: LoadCoordinator<LoadedImage>,
    inflight_prefetch_paths: HashSet<PathBuf>,
    decode_pool: LatestSlot<ForegroundDecodeTask>,
    prefetch_pool: LatestSlot<PrefetchTask>,

    pub active_image: Option<LoadedImage>,
    pub active_render: Option<Arc<RenderFrames>>,
    gpu_textures: GpuTextureCache<TextureHandle>,
    pending_upload_budget: PendingUploadBudget,
    upload_prep_tx: Sender<UploadPrepTask>,
    pending_upload_key: Option<(u64, RenderId, usize)>,
    prepared_upload: Option<PreparedUpload>,

    pub transform_tracker: TransformTracker,
    pub viewport: ViewportState,
    zoom_anim: SmoothZoomAnim,
    pub current_frame: usize,
    pub animation_playing: bool,
    anim_clock: AnimationClock,

    pub theme_mode: ThemeMode,
    pub show_checkerboard: bool,
    pub show_info_panel: bool,
    pub show_sort_menu: bool,
    pub fast_standby: bool,

    hwnd: Option<isize>,
    standby: StandbyPhase,
    standby_trim_policy: StandbyTrimPolicy,
    standby_trim_at: Option<Instant>,
    pub blank_for_standby: bool,
    visual_revision: u64,
    rendered_revision: u64,
    force_quit: bool,

    ipc_tx: Option<AsyncSender<IpcCommand>>,
    ipc_rx: Option<AsyncReceiver<IpcCommand>>,
    tray_handle: Option<TrayHandle>,

    bg_tx: Sender<BgEvent>,
    bg_rx: Receiver<BgEvent>,
    probe_tx: Sender<ProbeTask>,
    open_gen: u64,
    latest_open_gen: Arc<AtomicU64>,
    latest_load_gen: Arc<AtomicU64>,
    active_load: Option<ActiveLoadWait>,
    preload_nav_rx: Option<(u64, AsyncReceiver<FolderNavigator>)>,
    active_req_id: u64,
    active_req_drawn: bool,
    pending_prof_flush: bool,

    pub session: DisplaySession,
    pub show_loading_badge: bool,
    load_started_at: Option<Instant>,
    pub toast_message: Option<String>,
    toast_expires_at: Option<Instant>,

    pub is_dragging: bool,
    canvas_rect: Rect,
    pixels_per_point: f32,

    pub chrome_visible: bool,
    pub chrome_hovered: bool,
    last_chrome_activity: Instant,
    last_pointer_pos: Option<Pos2>,
    dir_scan_generation: u64,
    last_window_size: (f32, f32),
}

impl LuminaApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial_path: Option<PathBuf>,
        preload: Option<StartupPreload>,
        inflight_budget: InflightBudget,
        ipc_channel: Option<(AsyncSender<IpcCommand>, AsyncReceiver<IpcCommand>)>,
        config: AppConfig,
    ) -> Self {
        let hwnd = windows_integration::extract_win32_hwnd(cc);
        let theme_mode = config.theme_mode();
        apply_egui_theme(&cc.egui_ctx, theme_mode);
        if let Some(h) = hwnd {
            windows_integration::apply_win11_window_style(h, theme_mode == ThemeMode::Dark);
        }

        let show_checkerboard = config.show_checkerboard;
        let show_info_panel = config.show_info_panel;
        let fast_standby = config.fast_standby;
        let init_size = (config.window_width, config.window_height);

        let (ipc_tx, ipc_rx) = match ipc_channel {
            Some((tx, rx)) => {
                let ctx_wake = cc.egui_ctx.clone();
                let wake_hwnd = hwnd;
                rx.set_on_send(Arc::new(move || {
                    if let Some(h) = wake_hwnd {
                        windows_integration::wake_hidden_window_cloaked_async(h);
                    }
                    ctx_wake.request_repaint();
                }));
                (Some(tx), Some(rx))
            }
            None => (None, None),
        };
        let tray_handle = if fast_standby {
            ipc_tx.as_ref().map(|tx| TrayHandle::spawn(tx.clone()))
        } else {
            None
        };

        let (bg_tx, bg_rx) = mpsc::channel();
        let probe_tx = spawn_probe_pool();
        let upload_prep_tx = spawn_upload_prep_worker();
        let budget_cfg = inflight_budget.config();
        let decode_pool = spawn_foreground_decode_pool(budget_cfg.max_concurrent_decodes);
        let prefetch_pool = spawn_prefetch_pool(budget_cfg.max_concurrent_prefetches);
        let now = Instant::now();

        let mut app = Self {
            config,
            navigator: FolderNavigator::default(),
            browse_direction: BrowseDirection::Forward,
            cache: ImageCache::default(),
            inflight_budget,
            loader: LoadCoordinator::default(),
            inflight_prefetch_paths: HashSet::new(),
            decode_pool,
            prefetch_pool,
            active_image: None,
            active_render: None,
            gpu_textures: GpuTextureCache::new(
                budget_cfg.max_gpu_texture_bytes,
                budget_cfg.max_animated_gpu_frames,
            ),
            pending_upload_budget: PendingUploadBudget::new(budget_cfg.max_pending_upload_bytes),
            upload_prep_tx,
            pending_upload_key: None,
            prepared_upload: None,
            transform_tracker: TransformTracker::default(),
            viewport: ViewportState::default(),
            zoom_anim: SmoothZoomAnim::default(),
            current_frame: 0,
            animation_playing: true,
            anim_clock: AnimationClock::default(),
            theme_mode,
            show_checkerboard,
            show_info_panel,
            show_sort_menu: false,
            fast_standby,
            hwnd,
            standby: StandbyPhase::Visible,
            standby_trim_policy: StandbyTrimPolicy::from_env(),
            standby_trim_at: None,
            blank_for_standby: false,
            visual_revision: 0,
            rendered_revision: 0,
            force_quit: false,
            ipc_tx,
            ipc_rx,
            tray_handle,
            bg_tx,
            bg_rx,
            probe_tx,
            open_gen: 0,
            latest_open_gen: Arc::new(AtomicU64::new(0)),
            latest_load_gen: Arc::new(AtomicU64::new(0)),
            active_load: None,
            preload_nav_rx: None,
            active_req_id: 0,
            active_req_drawn: false,
            pending_prof_flush: false,
            session: DisplaySession::default(),
            show_loading_badge: false,
            load_started_at: None,
            toast_message: None,
            toast_expires_at: None,
            is_dragging: false,
            canvas_rect: Rect::from_min_size(Pos2::ZERO, egui::vec2(init_size.0, init_size.1)),
            pixels_per_point: cc.egui_ctx.pixels_per_point().max(0.5),
            chrome_visible: true,
            chrome_hovered: false,
            last_chrome_activity: now,
            last_pointer_pos: None,
            dir_scan_generation: 0,
            last_window_size: init_size,
        };

        if let Some(pre) = preload {
            app.attach_startup_preload(pre, &cc.egui_ctx);
        } else if let Some(path) = initial_path {
            app.open_path(&path, &cc.egui_ctx);
        }

        crate::startup_prof::mark_req(app.active_req_id, "after_lumina_app_new");
        app
    }

    fn apply_preload_outcome(
        &mut self,
        generation: u64,
        req_id: u64,
        outcome: PreloadOutcome,
        ctx: &egui::Context,
    ) {
        match outcome {
            PreloadOutcome::File { path, key, result } => {
                if self.session.load_generation != generation {
                    return;
                }
                let parent_dir = path.parent().map(Path::to_path_buf);
                if self.navigator.directory.is_none() {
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
                }
                self.session.requested_path = Some(path.clone());
                self.active_req_id = req_id;
                self.active_req_drawn = false;
                self.finish_foreground_decode_result(generation, path, key, result, ctx);
            }
            PreloadOutcome::Directory { nav, first_target } => {
                if self.session.load_generation != generation {
                    return;
                }
                if let Some(target) = first_target {
                    self.navigator = nav;
                    if self
                        .loader
                        .set_directory(self.navigator.directory.as_deref())
                    {
                        self.inflight_prefetch_paths.clear();
                    }
                    self.load_image_with_req(target, req_id, ctx);
                } else {
                    self.clear_active_view();
                    self.blank_for_standby = false;
                    self.session.load_error = Some(format!(
                        "未在 {} 中找到可支持的图片文件",
                        nav.directory
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    ));
                    ctx.send_viewport_cmd(ViewportCommand::Title(
                        "Lumina Image Viewer".to_string(),
                    ));
                }
            }
        }
    }

    fn attach_startup_preload(&mut self, preload: StartupPreload, ctx: &egui::Context) {
        let req_id = preload.req_id;
        self.active_req_id = req_id;
        self.active_req_drawn = false;

        let generation = self.session.begin_load(preload.raw_path.clone());
        self.latest_load_gen
            .store(generation, AtomicOrdering::Release);
        self.load_started_at = Some(Instant::now());

        if let Some(outcome) = preload.outcome_rx.try_recv() {
            crate::startup_prof::mark_req(req_id, "preload_decode_ready_frame1");
            self.apply_preload_outcome(generation, req_id, outcome, ctx);
        } else {
            let ctx_wake = ctx.clone();
            preload
                .outcome_rx
                .set_on_send(Arc::new(move || ctx_wake.request_repaint()));
            self.active_load = Some(ActiveLoadWait::Preload {
                generation,
                req_id,
                rx: preload.outcome_rx,
            });
        }

        self.dir_scan_generation = self.dir_scan_generation.wrapping_add(1);
        let scan_gen = self.dir_scan_generation;
        if let Some(nav) = preload.nav_rx.try_recv() {
            crate::startup_prof::mark_req(req_id, "preload_dir_ready_frame1");
            self.apply_async_navigator(nav, scan_gen, ctx);
        } else {
            let ctx_wake = ctx.clone();
            preload
                .nav_rx
                .set_on_send(Arc::new(move || ctx_wake.request_repaint()));
            self.preload_nav_rx = Some((scan_gen, preload.nav_rx));
        }
    }

    pub fn mark_active_draw_submitted(&mut self) {
        if !self.session.is_loading && !self.active_req_drawn {
            self.active_req_drawn = true;
            crate::startup_prof::mark_req(self.active_req_id, "draw_submitted");
            if crate::startup_prof::is_enabled() {
                self.pending_prof_flush = true;
            }
        }
    }

    fn bump_visual_revision(&mut self) -> u64 {
        self.visual_revision = self.visual_revision.wrapping_add(1).max(1);
        self.visual_revision
    }

    fn drop_gpu_textures_for(&mut self, render_id: RenderId) {
        self.gpu_textures.remove_render(render_id);
        if self
            .prepared_upload
            .as_ref()
            .is_some_and(|p| p.key.0 == render_id)
        {
            self.prepared_upload = None;
        }
    }

    fn drop_evicted_textures(&mut self, evicted: Vec<RenderId>) {
        let active_id = self.active_render.as_ref().map(|r| r.id);
        for id in evicted {
            if Some(id) != active_id {
                self.drop_gpu_textures_for(id);
            }
        }
    }

    pub fn desired_transform(&self) -> TransformState {
        self.transform_tracker.desired
    }

    pub fn applied_transform(&self) -> TransformState {
        self.transform_tracker.applied
    }

    /// Snapshot of the orientation bound to the currently displayed frame (used for clipboard copy).
    pub fn displayed_transform_snapshot(&self) -> TransformState {
        self.transform_tracker.applied
    }

    fn current_paint_frame_key(&self, render_id: RenderId) -> PaintFrameKey {
        PaintFrameKey {
            render_id,
            load_generation: self.session.load_generation,
            frame_index: self.current_frame,
            transform_version: self.transform_tracker.transform_version,
        }
    }

    pub fn actionable_displayed_path(&self) -> Option<&Path> {
        if self.active_image.is_none() {
            return None;
        }
        self.session
            .actionable_displayed_path(self.navigator.current().map(PathBuf::as_path))
    }

    pub fn update_canvas_rect_and_dpi(&mut self, rect: Rect, pixels_per_point: f32) {
        let ppp = pixels_per_point.max(0.5);
        let size_changed = (rect.width() - self.canvas_rect.width()).abs() > 0.5
            || (rect.height() - self.canvas_rect.height()).abs() > 0.5;
        let dpi_changed = (ppp - self.pixels_per_point).abs() > 0.001;
        self.canvas_rect = rect;
        self.pixels_per_point = ppp;
        if (size_changed || dpi_changed)
            && matches!(
                self.viewport.fit_mode,
                FitMode::FitToWindow | FitMode::FitWidth
            )
        {
            if let Some(active) = self.active_image.as_ref() {
                let (ew, eh) = self
                    .applied_transform()
                    .effective_dimensions(active.metadata.width, active.metadata.height);
                self.sync_fit_for_dimensions(ew, eh);
            }
        }
    }

    fn effective_canvas_size(&self) -> (f32, f32) {
        let w = self.canvas_rect.width().max(200.0);
        let h = self.canvas_rect.height().max(200.0);
        let right_inset = if self.show_info_panel { 326.0 } else { 0.0 };
        ((w - right_inset).max(120.0), h)
    }

    fn sync_fit_for_dimensions(&mut self, img_w: u32, img_h: u32) {
        if self.canvas_rect.width() > 10.0 && self.canvas_rect.height() > 10.0 {
            let (vw, vh) = self.effective_canvas_size();
            if self.viewport.fit_mode == FitMode::FitWidth {
                self.viewport.sync_fit_if_needed_dpi(
                    img_w as f32,
                    img_h as f32,
                    vw,
                    vh,
                    self.pixels_per_point,
                );
            } else {
                self.viewport.set_fit_dpi(
                    img_w as f32,
                    img_h as f32,
                    vw,
                    vh,
                    self.pixels_per_point,
                );
            }
        } else {
            self.viewport.fit_mode = FitMode::FitToWindow;
            self.viewport.pan_x = 0.0;
            self.viewport.pan_y = 0.0;
        }
    }

    /// Ensures the current frame of `base_render` is uploaded to OpenGL GPU memory,
    /// strictly enforcing `max_texture_side` and recording R2-02 paint failure on error.
    /// Always reuses `(base_render.id, frame_idx)` across all rotations/flips (PERF-02!).
    pub fn ensure_active_frame_texture(
        &mut self,
        ctx: &egui::Context,
    ) -> Option<(PaintFrameKey, TextureId, bool, u32, u32, TransformState)> {
        let active = self.active_image.as_ref()?;
        let render = active.base_render.clone();
        let has_alpha = active.metadata.has_alpha;
        let transform = self.applied_transform();
        let (eff_w, eff_h) =
            transform.effective_dimensions(active.metadata.width, active.metadata.height);
        let frame_idx = self
            .current_frame
            .min(render.frame_count().saturating_sub(1));
        let paint_key = PaintFrameKey {
            render_id: render.id,
            load_generation: self.session.load_generation,
            frame_index: frame_idx,
            transform_version: self.transform_tracker.transform_version,
        };
        let key = (render.id, frame_idx);

        if let Some(handle) = self.gpu_textures.get_and_touch(&key) {
            if !self.session.is_loading && !self.active_req_drawn {
                crate::startup_prof::mark_req(self.active_req_id, "tex_cache_hit");
            }
            return Some((paint_key, handle.id(), has_alpha, eff_w, eff_h, transform));
        }

        let (fw, fh) = render.size(frame_idx);
        let max_side = ctx.input(|i| i.max_texture_side).max(2048);
        if fw == 0 || fh == 0 || fw as usize > max_side || fh as usize > max_side {
            let msg =
                format!("GPU 纹理尺寸超出显卡限制（{fw} × {fh} px > OpenGL 上限 {max_side} px）");
            self.session.mark_paint_failed_frame(paint_key, msg);
            return None;
        }

        let anim_window = if active.metadata.is_animated && render.frame_count() > 1 {
            Some((render.id, frame_idx, render.frame_count()))
        } else {
            None
        };

        // Check whether a background-prepared ColorImage for this exact (generation, key) is ready
        if let Some(prep) = self.prepared_upload.take() {
            if prep.generation == self.session.load_generation && prep.key == key {
                self.pending_upload_key = None;
                let tex_opts = TextureOptions {
                    magnification: TextureFilter::Linear,
                    minification: TextureFilter::Linear,
                    ..Default::default()
                };
                let handle = ctx.load_texture(
                    format!("lumina_{}_{}", render.id.0, frame_idx),
                    egui::ImageData::Color(prep.image),
                    tex_opts,
                );
                let tex_id = handle.id();
                let byte_size = handle.byte_size();
                crate::startup_prof::mark_req_detail(
                    self.active_req_id,
                    "tex_upload_done",
                    format!("{byte_size}B"),
                );
                self.gpu_textures
                    .insert_with_protection(key, handle, byte_size, key, anim_window);
                return Some((paint_key, tex_id, has_alpha, eff_w, eff_h, transform));
            }
            // Stale prepared buffer dropped immediately, releasing PendingUploadPermit
        }

        // For oversized frames (>24 MiB), offload ColorImage conversion to bounded background prep
        // worker (strictly capped by PendingUploadBudget & double-fenced by load_generation).
        let frame_bytes = render.frame_byte_len(frame_idx);
        if frame_bytes > OFFLOAD_COLOR_PREP_THRESHOLD_BYTES {
            let gen_id = self.session.load_generation;
            let wanted = (gen_id, render.id, frame_idx);
            if self.pending_upload_key != Some(wanted) {
                if let Some(permit) = self.pending_upload_budget.try_reserve(frame_bytes) {
                    self.pending_upload_key = Some(wanted);
                    let _ = self.upload_prep_tx.send(UploadPrepTask {
                        generation: gen_id,
                        req_id: self.active_req_id,
                        render,
                        frame_idx,
                        has_alpha,
                        permit,
                        latest_load_gen: self.latest_load_gen.clone(),
                        tx: self.bg_tx.clone(),
                        ctx: ctx.clone(),
                    });
                    return None;
                }
            } else {
                return None;
            }
        }

        // Fast synchronous path for normal frames (<=24 MiB) or when upload prep queue is busy
        crate::startup_prof::mark_req_detail(
            self.active_req_id,
            "tex_prepare_start",
            format!("{fw}x{fh} f={frame_idx}"),
        );
        let Some(color_img) = render.to_color_image_arc(frame_idx, has_alpha) else {
            self.session
                .mark_paint_failed_frame(paint_key, "无法构建 GPU 纹理图像数据".to_string());
            return None;
        };
        crate::startup_prof::mark_req(self.active_req_id, "tex_convert_done");

        let tex_opts = TextureOptions {
            magnification: TextureFilter::Linear,
            minification: TextureFilter::Linear,
            ..Default::default()
        };
        let handle = ctx.load_texture(
            format!("lumina_{}_{}", render.id.0, frame_idx),
            egui::ImageData::Color(color_img),
            tex_opts,
        );
        let tex_id = handle.id();
        let byte_size = handle.byte_size();
        crate::startup_prof::mark_req_detail(
            self.active_req_id,
            "tex_upload_done",
            format!("{byte_size}B"),
        );
        self.gpu_textures
            .insert_with_protection(key, handle, byte_size, key, anim_window);
        Some((paint_key, tex_id, has_alpha, eff_w, eff_h, transform))
    }

    // ---- Standby Hide & Zero-Stale-Frame Warm Wake ----

    pub fn request_close_or_hide(&mut self, ctx: &egui::Context) {
        if self.force_quit || !self.fast_standby || self.hwnd.is_none() || self.ipc_tx.is_none() {
            if let Some(hwnd) = self.hwnd {
                windows_integration::set_window_cloaked(hwnd, false);
            }
            self.tray_handle = None;
            self.save_window_size_if_valid();
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        let is_fs = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if is_fs {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
        self.save_window_size_if_valid();

        // Cloak immediately (<1ms vanish), clear all RAM/VRAM images, render 1 blank OpenGL frame
        // to wipe previous pixels from swapchain, then SW_HIDE + uncloak.
        if let Some(hwnd) = self.hwnd {
            windows_integration::set_window_cloaked(hwnd, true);
        }
        self.dir_scan_generation = self.dir_scan_generation.wrapping_add(1);
        self.preload_nav_rx = None;
        self.show_sort_menu = false;
        self.show_loading_badge = false;
        self.load_started_at = None;
        self.blank_for_standby = true;
        self.clear_active_view();
        let evicted = self.cache.clear();
        self.drop_evicted_textures(evicted);
        self.gpu_textures.clear();
        ctx.send_viewport_cmd(ViewportCommand::Title("Lumina Image Viewer".to_string()));
        self.bump_visual_revision();
        self.standby = StandbyPhase::HidingBlankFrame;
        ctx.request_repaint();
    }

    pub fn quit_completely(&mut self, ctx: &egui::Context) {
        self.force_quit = true;
        self.save_window_size_if_valid();
        if !self.blank_for_standby && self.standby == StandbyPhase::Visible {
            if let Some(hwnd) = self.hwnd {
                windows_integration::set_window_cloaked(hwnd, false);
            }
        }
        self.tray_handle = None;
        self.clear_active_view();
        let _ = self.cache.clear();
        self.gpu_textures.clear();
        ctx.send_viewport_cmd(ViewportCommand::Close);
        ctx.request_repaint();
    }

    fn begin_cloaked_reveal(&mut self, was_hidden: bool, target_rev: u64, ctx: &egui::Context) {
        let is_vis = self
            .hwnd
            .is_some_and(windows_integration::is_window_visible_hwnd);
        let is_min = self.hwnd.is_some_and(windows_integration::is_iconic_hwnd);
        if was_hidden || !is_vis || is_min {
            if let Some(hwnd) = self.hwnd {
                windows_integration::set_window_cloaked(hwnd, true);
                if !is_vis || is_min {
                    windows_integration::show_window_hwnd_no_activate(hwnd);
                }
            }
            if is_min {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            }
        }
        self.standby = StandbyPhase::WakingPaintCloaked {
            target_rev,
            painted_once: false,
            started: Instant::now(),
        };
        ctx.request_repaint();
    }

    fn finish_reveal_uncloak_and_focus(&mut self, ctx: &egui::Context) {
        let req_id = self.active_req_id;
        if let Some(hwnd) = self.hwnd {
            crate::startup_prof::mark_req(req_id, "before_dwm_flush");
            windows_integration::dwm_flush();
            crate::startup_prof::mark_req(req_id, "after_dwm_flush_before_uncloak");
            windows_integration::set_window_cloaked(hwnd, false);
            crate::startup_prof::mark_req(req_id, "window_uncloaked");
            windows_integration::activate_window_hwnd(hwnd);
        }
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.zoom_anim.cancel();
        if let Some(active) = self.active_image.as_ref() {
            self.anim_clock
                .resync(&active.frame_delays_ms, Instant::now());
        }
        crate::startup_prof::mark_req(req_id, "warm_window_shown");
        crate::startup_prof::flush_async();
        self.pending_prof_flush = false;
        self.standby = StandbyPhase::Visible;
    }

    fn save_window_size_if_valid(&mut self) {
        let (w, h) = self.last_window_size;
        if w >= 640.0 && h >= 440.0 {
            self.config.window_width = w;
            self.config.window_height = h;
            self.config.save();
        }
    }

    // ---- Background Event & IPC Polling (runs inside App::logic even when hidden!) ----

    fn drain_ipc(&mut self, ctx: &egui::Context) {
        let mut latest_cmd = None;
        if let Some(ref rx) = self.ipc_rx {
            while let Some(cmd) = rx.try_recv() {
                let is_quit = matches!(cmd, IpcCommand::Quit);
                latest_cmd = Some(cmd);
                if is_quit {
                    break;
                }
            }
        }
        let Some(cmd) = latest_cmd else {
            return;
        };

        match cmd {
            IpcCommand::Open(path) => {
                self.standby_trim_at = None;
                let req_id = crate::startup_prof::next_request_id();
                self.active_req_id = req_id;
                self.active_req_drawn = false;
                crate::startup_prof::mark_req(req_id, "ipc_open_received");
                let was_hidden = matches!(
                    self.standby,
                    StandbyPhase::Hidden
                        | StandbyPhase::HidingBlankFrame
                        | StandbyPhase::HidingAfterSwap
                ) || self.hwnd.is_some_and(|h| {
                    !windows_integration::is_window_visible_hwnd(h)
                        || windows_integration::is_iconic_hwnd(h)
                });
                if was_hidden {
                    if let Some(hwnd) = self.hwnd {
                        windows_integration::set_window_cloaked(hwnd, true);
                        if !windows_integration::is_window_visible_hwnd(hwnd) {
                            windows_integration::show_window_hwnd_no_activate(hwnd);
                        }
                    }
                    self.blank_for_standby = true;
                    self.standby = StandbyPhase::WakingDecodeWait {
                        was_hidden: true,
                        started: Instant::now(),
                    };
                } else {
                    self.blank_for_standby = false;
                    if let Some(hwnd) = self.hwnd {
                        windows_integration::activate_window_hwnd(hwnd);
                    }
                }
                self.open_path_with_req(&path, req_id, ctx);
                if matches!(self.standby, StandbyPhase::WakingDecodeWait { .. }) {
                    ctx.request_repaint_after(Duration::from_millis(180));
                }
            }
            IpcCommand::Show => {
                self.standby_trim_at = None;
                let was_hidden = matches!(
                    self.standby,
                    StandbyPhase::Hidden
                        | StandbyPhase::HidingBlankFrame
                        | StandbyPhase::HidingAfterSwap
                );
                self.blank_for_standby = false;
                let rev = self.bump_visual_revision();
                self.begin_cloaked_reveal(was_hidden, rev, ctx);
            }
            IpcCommand::Quit => {
                self.quit_completely(ctx);
            }
        }
    }

    fn poll_async_loads(&mut self, ctx: &egui::Context) {
        // 1. Poll T=0ms preload directory scan if still pending
        if let Some((scan_gen, nav_rx)) = self.preload_nav_rx.take() {
            if let Some(nav) = nav_rx.try_recv() {
                self.apply_async_navigator(nav, scan_gen, ctx);
            } else {
                self.preload_nav_rx = Some((scan_gen, nav_rx));
            }
        }

        // 2. Poll active foreground decode / permit future using event-driven egui waker
        let Some(wait) = self.active_load.take() else {
            return;
        };

        match wait {
            ActiveLoadWait::Preload {
                generation,
                req_id,
                rx,
            } => {
                if let Some(outcome) = rx.try_recv() {
                    self.apply_preload_outcome(generation, req_id, outcome, ctx);
                } else {
                    self.active_load = Some(ActiveLoadWait::Preload {
                        generation,
                        req_id,
                        rx,
                    });
                }
            }
            ActiveLoadWait::Probing { generation } => {
                self.active_load = Some(ActiveLoadWait::Probing { generation });
            }
            ActiveLoadWait::SharedJob {
                generation,
                path,
                key,
                mut handle,
                joined_prefetch,
            } => {
                let waker = egui_repaint_waker(ctx.clone());
                let mut cx = Context::from_waker(&waker);
                match Pin::new(&mut handle).poll(&mut cx) {
                    Poll::Ready(res) => {
                        if joined_prefetch
                            && matches!(&res, Err(e) if e.starts_with(PREFETCH_BUDGET_SKIP_PREFIX))
                        {
                            // Joined prefetch skipped oversized file -> estimate off UI thread then
                            // wait asynchronously for a real foreground permit (R2-05!).
                            self.spawn_promoted_retry_estimate(generation, path, key, ctx);
                        } else {
                            self.finish_foreground_decode_result(generation, path, key, res, ctx);
                        }
                    }
                    Poll::Pending => {
                        self.active_load = Some(ActiveLoadWait::SharedJob {
                            generation,
                            path,
                            key,
                            handle,
                            joined_prefetch,
                        });
                    }
                }
            }
            ActiveLoadWait::PromotedRetryWaitPermit {
                generation,
                path,
                key,
                mut permit_fut,
            } => {
                let waker = egui_repaint_waker(ctx.clone());
                let mut cx = Context::from_waker(&waker);
                match Pin::new(&mut permit_fut).poll(&mut cx) {
                    Poll::Ready(permit) => {
                        self.spawn_promoted_retry_decode(generation, path, key, permit, ctx);
                    }
                    Poll::Pending => {
                        self.active_load = Some(ActiveLoadWait::PromotedRetryWaitPermit {
                            generation,
                            path,
                            key,
                            permit_fut,
                        });
                    }
                }
            }
            ActiveLoadWait::PromotedRetryDecoding { generation } => {
                self.active_load = Some(ActiveLoadWait::PromotedRetryDecoding { generation });
            }
        }
    }

    fn drain_bg_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.bg_rx.try_recv() {
            match ev {
                BgEvent::OpenPathProbed {
                    open_gen,
                    req_id,
                    normalized,
                    is_dir,
                    key,
                } => {
                    if open_gen != self.open_gen {
                        continue;
                    }
                    self.finish_open_path_probed(normalized, is_dir, key, req_id, ctx);
                }
                BgEvent::SwitchPathProbed {
                    generation,
                    req_id,
                    path,
                    key,
                } => {
                    if generation != self.session.load_generation {
                        continue;
                    }
                    self.continue_load_with_probed_key(generation, req_id, path, key, ctx);
                }
                BgEvent::DirScanDone {
                    scan_gen,
                    nav,
                    first_target,
                    from_directory_open,
                } => {
                    if scan_gen != self.dir_scan_generation {
                        continue;
                    }
                    if from_directory_open {
                        if let Some(target) = first_target {
                            self.navigator = nav;
                            if self
                                .loader
                                .set_directory(self.navigator.directory.as_deref())
                            {
                                self.inflight_prefetch_paths.clear();
                            }
                            self.load_image(target, ctx);
                        } else {
                            self.clear_active_view();
                            self.blank_for_standby = false;
                            self.session.load_error = Some(format!(
                                "未在 {} 中找到可支持的图片文件",
                                nav.directory
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default()
                            ));
                            ctx.send_viewport_cmd(ViewportCommand::Title(
                                "Lumina Image Viewer".to_string(),
                            ));
                            let rev = self.bump_visual_revision();
                            if let StandbyPhase::WakingDecodeWait { was_hidden, .. } = self.standby
                            {
                                self.begin_cloaked_reveal(was_hidden, rev, ctx);
                            }
                        }
                    } else {
                        self.apply_async_navigator(nav, scan_gen, ctx);
                    }
                }
                BgEvent::PromotedRetryEstimate {
                    generation,
                    path,
                    key,
                    estimated_bytes,
                } => {
                    if generation != self.session.load_generation {
                        continue;
                    }
                    let permit_fut = self
                        .inflight_budget
                        .acquire_foreground_async(estimated_bytes);
                    self.active_load = Some(ActiveLoadWait::PromotedRetryWaitPermit {
                        generation,
                        path,
                        key,
                        permit_fut,
                    });
                    self.poll_async_loads(ctx);
                }
                BgEvent::PromotedRetryDecoded {
                    generation,
                    path,
                    key,
                    result,
                } => {
                    if generation != self.session.load_generation {
                        continue;
                    }
                    self.active_load = None;
                    self.finish_foreground_decode_result(generation, path, key, result, ctx);
                }
                BgEvent::PrefetchDone {
                    path,
                    epoch,
                    outcome,
                } => {
                    self.inflight_prefetch_paths.remove(&path);
                    if !self.loader.should_commit_prefetch(epoch) {
                        continue;
                    }
                    if let Some((key, Ok(loaded))) = outcome {
                        if !self.cache.contains_key(&key) {
                            let evicted = self.cache.insert(key, loaded);
                            self.drop_evicted_textures(evicted);
                        }
                    }
                }
                BgEvent::TexturePrepared {
                    generation,
                    req_id,
                    render_id,
                    frame_idx,
                    image,
                    permit,
                } => {
                    if generation != self.session.load_generation {
                        // Drop stale prepared ColorImage & release PendingUploadPermit immediately
                        drop(image);
                        drop(permit);
                        continue;
                    }
                    let _ = req_id;
                    self.prepared_upload = Some(PreparedUpload {
                        generation,
                        key: (render_id, frame_idx),
                        image,
                        _permit: permit,
                    });
                    ctx.request_repaint();
                }
                BgEvent::DialogPicked(path) => {
                    self.open_path(&path, ctx);
                }
            }
        }
    }

    fn apply_async_navigator(
        &mut self,
        mut nav: FolderNavigator,
        scan_gen: u64,
        ctx: &egui::Context,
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
            self.inflight_prefetch_paths.clear();
        }
        self.schedule_prefetch(ctx);
    }

    fn clear_active_view(&mut self) {
        self.session.clear_view();
        self.loader.invalidate_prefetches();
        self.inflight_prefetch_paths.clear();
        self.transform_tracker.reset();
        self.zoom_anim.cancel();
        self.current_frame = 0;
        self.animation_playing = true;
        self.anim_clock.reset(&[], Instant::now());
        self.active_load = None;
        self.pending_upload_key = None;
        self.prepared_upload = None;
        self.load_started_at = None;
        self.show_loading_badge = false;
        if let Some(old_active) = self.active_render.take() {
            self.drop_gpu_textures_for(old_active.id);
        }
        self.active_image = None;
    }

    // ---- File Opening & Directory Scanning ----

    pub fn open_path(&mut self, path: &Path, ctx: &egui::Context) {
        let req_id = crate::startup_prof::next_request_id();
        self.active_req_id = req_id;
        self.active_req_drawn = false;
        self.open_path_with_req(path, req_id, ctx);
    }

    fn open_path_with_req(&mut self, path: &Path, req_id: u64, ctx: &egui::Context) {
        self.open_gen = self.open_gen.wrapping_add(1);
        let open_gen = self.open_gen;
        self.latest_open_gen
            .store(open_gen, AtomicOrdering::Release);
        let _ = self.probe_tx.send(ProbeTask::OpenPath {
            open_gen,
            req_id,
            raw_path: path.to_path_buf(),
            latest_open_gen: self.latest_open_gen.clone(),
            tx: self.bg_tx.clone(),
            ctx: ctx.clone(),
        });
    }

    fn finish_open_path_probed(
        &mut self,
        normalized: PathBuf,
        is_dir: bool,
        key: Option<LoadKey>,
        req_id: u64,
        ctx: &egui::Context,
    ) {
        let dir_for_sort = if is_dir {
            normalized.clone()
        } else {
            normalized
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        };
        let sort_opts = self.config.sort_for_directory(&dir_for_sort);

        if !is_dir {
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
                    self.inflight_prefetch_paths.clear();
                }
            }

            if let Some(probed_key) = key {
                let generation = self.session.begin_load(normalized.clone());
                self.latest_load_gen
                    .store(generation, AtomicOrdering::Release);
                self.show_loading_badge = false;
                self.load_started_at = Some(Instant::now());
                self.active_req_id = req_id;
                self.active_req_drawn = false;
                self.continue_load_with_probed_key(
                    generation,
                    req_id,
                    normalized.clone(),
                    probed_key,
                    ctx,
                );
            } else {
                self.load_image_with_req(normalized.clone(), req_id, ctx);
            }

            self.dir_scan_generation = self.dir_scan_generation.wrapping_add(1);
            let scan_gen = self.dir_scan_generation;
            let tx = self.bg_tx.clone();
            let ctx_wake = ctx.clone();
            thread::Builder::new()
                .name("lumina-dir-scan".into())
                .spawn(move || {
                    crate::startup_prof::mark_req(req_id, "dir_scan_start");
                    let mut nav = FolderNavigator::default();
                    let _ = nav.open_path_with_sort(&normalized, sort_opts);
                    crate::startup_prof::mark_req_detail(
                        req_id,
                        "dir_scan_done",
                        format!("entries={}", nav.len()),
                    );
                    let _ = tx.send(BgEvent::DirScanDone {
                        scan_gen,
                        nav,
                        first_target: None,
                        from_directory_open: false,
                    });
                    ctx_wake.request_repaint();
                })
                .ok();
            return;
        }

        // Opening a directory directly
        self.dir_scan_generation = self.dir_scan_generation.wrapping_add(1);
        let scan_gen = self.dir_scan_generation;
        let tx = self.bg_tx.clone();
        let ctx_wake = ctx.clone();
        thread::Builder::new()
            .name("lumina-dir-open".into())
            .spawn(move || {
                crate::startup_prof::mark_req(req_id, "dir_scan_start");
                let mut nav = FolderNavigator::default();
                let first_target = nav.open_path_with_sort(&normalized, sort_opts);
                crate::startup_prof::mark_req_detail(
                    req_id,
                    "dir_scan_done",
                    format!("entries={}", nav.len()),
                );
                let _ = tx.send(BgEvent::DirScanDone {
                    scan_gen,
                    nav,
                    first_target,
                    from_directory_open: true,
                });
                ctx_wake.request_repaint();
            })
            .ok();
    }

    fn load_image(&mut self, path: PathBuf, ctx: &egui::Context) {
        let req_id = crate::startup_prof::next_request_id();
        crate::startup_prof::mark_req(req_id, "switch_input");
        self.load_image_with_req(path, req_id, ctx);
    }

    fn load_image_with_req(&mut self, path: PathBuf, req_id: u64, ctx: &egui::Context) {
        let generation = self.session.begin_load(path.clone());
        self.latest_load_gen
            .store(generation, AtomicOrdering::Release);
        self.active_req_id = req_id;
        self.active_req_drawn = false;
        // Preserve previous image's viewport, applied transform, and GPU texture while loading
        // so switching never jolts the previous image (R2-01 + anti-flicker).
        self.show_loading_badge = false;
        self.load_started_at = Some(Instant::now());

        // Request delayed repaint at 120ms to reveal subtle loading badge only if slow
        if self.active_image.is_some() {
            ctx.request_repaint_after(Duration::from_millis(125));
        }

        // Offload `FileVersion::from_path` (`fs::metadata`) onto the bounded 2-thread probe pool
        // so slow/network paths never block the UI thread while strictly preserving version checks.
        self.active_load = Some(ActiveLoadWait::Probing { generation });
        let _ = self.probe_tx.send(ProbeTask::SwitchPath {
            generation,
            req_id,
            path,
            latest_load_gen: self.latest_load_gen.clone(),
            tx: self.bg_tx.clone(),
            ctx: ctx.clone(),
        });
    }

    fn continue_load_with_probed_key(
        &mut self,
        generation: u64,
        req_id: u64,
        path: PathBuf,
        key: LoadKey,
        ctx: &egui::Context,
    ) {
        if generation != self.session.load_generation {
            return;
        }

        // Fast path: version-validated cache hit (instant switch!)
        if let Some(cached) = self.cache.get_key(&key) {
            crate::startup_prof::mark_req(req_id, "cache_hit");
            self.active_load = None;
            if self
                .session
                .finish_load_ok(generation, path, cached.base_render.id)
            {
                self.apply_loaded_image(cached, ctx);
                self.schedule_prefetch(ctx);
            }
            return;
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
                    self.decode_pool.push(ForegroundDecodeTask {
                        generation,
                        req_id,
                        path: path.clone(),
                        completer,
                        budget: budget_tracker,
                        latest_load_gen: self.latest_load_gen.clone(),
                        ctx: ctx.clone(),
                    });
                    (handle, false)
                }
            };

        self.active_load = Some(ActiveLoadWait::SharedJob {
            generation,
            path,
            key,
            handle,
            joined_prefetch,
        });
        // Immediately register our egui waker onto the SharedJobHandle
        self.poll_async_loads(ctx);
    }

    fn spawn_promoted_retry_estimate(
        &mut self,
        generation: u64,
        path: PathBuf,
        key: LoadKey,
        ctx: &egui::Context,
    ) {
        let cfg = self.inflight_budget.config();
        let tx = self.bg_tx.clone();
        let ctx_wake = ctx.clone();
        self.active_load = Some(ActiveLoadWait::PromotedRetryDecoding { generation });
        thread::Builder::new()
            .name("lumina-retry-est".into())
            .spawn(move || {
                let estimated_bytes =
                    estimate_decoded_frame_bytes(&path).min(cfg.max_single_image_bytes);
                let _ = tx.send(BgEvent::PromotedRetryEstimate {
                    generation,
                    path,
                    key,
                    estimated_bytes,
                });
                ctx_wake.request_repaint();
            })
            .ok();
    }

    fn spawn_promoted_retry_decode(
        &mut self,
        generation: u64,
        path: PathBuf,
        key: LoadKey,
        permit: BudgetPermit,
        ctx: &egui::Context,
    ) {
        let cfg = self.inflight_budget.config();
        let tx = self.bg_tx.clone();
        let ctx_wake = ctx.clone();
        self.active_load = Some(ActiveLoadWait::PromotedRetryDecoding { generation });
        thread::Builder::new()
            .name("lumina-retry-decode".into())
            .spawn(move || {
                let _permit = permit;
                let result =
                    LoadedImage::load_from_path_with_budget(&path, &cfg, DecodeRole::Foreground);
                let _ = tx.send(BgEvent::PromotedRetryDecoded {
                    generation,
                    path,
                    key,
                    result,
                });
                ctx_wake.request_repaint();
            })
            .ok();
    }

    fn finish_foreground_decode_result(
        &mut self,
        generation: u64,
        path: PathBuf,
        key: LoadKey,
        decode_result: Result<LoadedImage, String>,
        ctx: &egui::Context,
    ) {
        if self.session.load_generation != generation {
            return;
        }
        match decode_result {
            Ok(loaded) => {
                let evicted = self.cache.insert(key, loaded.clone());
                self.drop_evicted_textures(evicted);
                if self
                    .session
                    .finish_load_ok(generation, path, loaded.base_render.id)
                {
                    self.apply_loaded_image(loaded, ctx);
                    self.schedule_prefetch(ctx);
                }
            }
            Err(err) => {
                let clean_err = err
                    .strip_prefix(PREFETCH_BUDGET_SKIP_PREFIX)
                    .unwrap_or(&err)
                    .to_string();
                if self.session.finish_load_err(generation, clean_err) {
                    self.load_started_at = None;
                    self.show_loading_badge = false;
                    self.blank_for_standby = false;
                    self.transform_tracker.reset();
                    if let Some(old_act) = self.active_render.take() {
                        self.drop_gpu_textures_for(old_act.id);
                    }
                    self.active_image = None;
                    let rev = self.bump_visual_revision();
                    if let StandbyPhase::WakingDecodeWait { was_hidden, .. } = self.standby {
                        self.begin_cloaked_reveal(was_hidden, rev, ctx);
                    }
                }
            }
        }
    }

    fn apply_loaded_image(&mut self, loaded: LoadedImage, ctx: &egui::Context) {
        let title = format!("{} — Lumina", loaded.metadata.file_name);
        ctx.send_viewport_cmd(ViewportCommand::Title(title));
        crate::startup_prof::mark_req(self.active_req_id, "apply_loaded_image_done");

        // Atomically reset per-image state at the exact frame the new image swaps in.
        self.load_started_at = None;
        self.show_loading_badge = false;
        self.blank_for_standby = false;
        self.transform_tracker.reset();
        self.viewport = ViewportState::default();
        self.zoom_anim.cancel();
        self.current_frame = 0;
        self.animation_playing = true;
        self.anim_clock
            .reset(&loaded.frame_delays_ms, Instant::now());

        let preview_note = loaded.metadata.preview_note.clone();
        self.sync_fit_for_dimensions(loaded.metadata.width, loaded.metadata.height);
        let paint_key = self.current_paint_frame_key(loaded.base_render.id);
        self.session.set_active_frame_state(paint_key);
        self.active_render = Some(loaded.base_render.clone());
        self.active_image = Some(loaded);

        if let Some(note) = preview_note {
            self.show_toast(note);
        }

        let target_rev = self.bump_visual_revision();
        self.bump_chrome_activity();

        if let StandbyPhase::WakingDecodeWait { was_hidden, .. } = self.standby {
            self.begin_cloaked_reveal(was_hidden, target_rev, ctx);
        }
        ctx.request_repaint();
    }

    /// Pure in-memory UI prefetch dispatch prioritized along `self.browse_direction`,
    /// bounded by a persistent `PrefetchPool` so neither UI thread I/O nor cross-directory
    /// header-probe concurrency can ever spike (R2-07 + PERF-04!).
    fn schedule_prefetch(&mut self, ctx: &egui::Context) {
        let targets = self
            .navigator
            .prefetch_targets_for_direction(self.browse_direction);
        let cfg = self.inflight_budget.config();
        let current_epoch = self.loader.directory_epoch();

        for target in targets {
            if self.inflight_prefetch_paths.len() >= cfg.max_concurrent_prefetches {
                break;
            }
            if self.inflight_prefetch_paths.contains(&target)
                || self.loader.has_inflight_path(&target)
                || self.cache.contains_path(&target)
            {
                continue;
            }

            self.inflight_prefetch_paths.insert(target.clone());
            self.prefetch_pool.push(PrefetchTask {
                target,
                epoch: current_epoch,
                coord_handle: self.loader.prefetch_handle(),
                budget: self.inflight_budget.clone(),
                tx: self.bg_tx.clone(),
                ctx: ctx.clone(),
            });
        }
    }

    // ---- Navigation, Zoom, Transform, Sort, Theme, File Actions ----

    pub fn next_image(&mut self, ctx: &egui::Context) {
        self.browse_direction = BrowseDirection::Forward;
        if let Some(path) = self.navigator.next() {
            self.load_image(path, ctx);
        }
    }

    pub fn prev_image(&mut self, ctx: &egui::Context) {
        self.browse_direction = BrowseDirection::Backward;
        if let Some(path) = self.navigator.prev() {
            self.load_image(path, ctx);
        }
    }

    #[allow(dead_code)]
    pub fn first_image(&mut self, ctx: &egui::Context) {
        self.browse_direction = BrowseDirection::Forward;
        if let Some(path) = self.navigator.first() {
            self.load_image(path, ctx);
        }
    }

    #[allow(dead_code)]
    pub fn last_image(&mut self, ctx: &egui::Context) {
        self.browse_direction = BrowseDirection::Backward;
        if let Some(path) = self.navigator.last() {
            self.load_image(path, ctx);
        }
    }

    pub fn cancel_zoom_animation(&mut self) {
        self.zoom_anim.cancel();
    }

    pub fn zoom_step(&mut self, zoom_in: bool) {
        let factor = if zoom_in { 1.25 } else { 1.0 / 1.25 };
        self.zoom_anim
            .impulse(&mut self.viewport, factor, 0.0, 0.0, Instant::now());
        self.bump_chrome_activity();
    }

    pub fn zoom_around_screen_pos(&mut self, factor: f32, screen_pos: Pos2) {
        let (vw, vh) = self.effective_canvas_size();
        let center_x = self.canvas_rect.left() + vw * 0.5;
        let center_y = self.canvas_rect.top() + vh * 0.5;
        self.zoom_anim.impulse(
            &mut self.viewport,
            factor,
            screen_pos.x - center_x,
            screen_pos.y - center_y,
            Instant::now(),
        );
        self.bump_chrome_activity();
    }

    pub fn zoom_around_screen_pos_immediate(&mut self, factor: f32, screen_pos: Pos2) {
        self.zoom_anim.cancel();
        let (vw, vh) = self.effective_canvas_size();
        let center_x = self.canvas_rect.left() + vw * 0.5;
        let center_y = self.canvas_rect.top() + vh * 0.5;
        self.viewport
            .zoom_around_cursor(factor, screen_pos.x - center_x, screen_pos.y - center_y);
        self.bump_chrome_activity();
    }

    pub fn fit_to_window(&mut self) {
        self.zoom_anim.cancel();
        self.viewport.fit_mode = FitMode::FitToWindow;
        if let Some(active) = self.active_image.as_ref() {
            let (ew, eh) = self
                .applied_transform()
                .effective_dimensions(active.metadata.width, active.metadata.height);
            self.sync_fit_for_dimensions(ew, eh);
        }
        self.bump_chrome_activity();
    }

    pub fn fit_to_width(&mut self) {
        self.zoom_anim.cancel();
        if let Some(active) = self.active_image.as_ref() {
            let (ew, eh) = self
                .applied_transform()
                .effective_dimensions(active.metadata.width, active.metadata.height);
            let (vw, vh) = self.effective_canvas_size();
            self.viewport
                .set_fit_width_dpi(ew as f32, eh as f32, vw, vh, self.pixels_per_point);
        }
        self.bump_chrome_activity();
    }

    pub fn scroll_fit_width(&mut self, delta_y_logical: f32) {
        self.zoom_anim.cancel();
        if let Some(active) = self.active_image.as_ref() {
            let (_, eh) = self
                .applied_transform()
                .effective_dimensions(active.metadata.width, active.metadata.height);
            let (_, vh) = self.effective_canvas_size();
            self.viewport.scroll_vertical_fit_width(
                delta_y_logical * 1.4,
                eh as f32,
                vh,
                self.pixels_per_point,
            );
            self.bump_chrome_activity();
        }
    }

    pub fn set_actual_size(&mut self) {
        self.zoom_anim.cancel();
        self.viewport.set_actual_size();
        self.bump_chrome_activity();
    }

    pub fn toggle_fit_actual(&mut self) {
        if self.viewport.fit_mode == FitMode::ActualSize {
            self.fit_to_window();
        } else {
            self.set_actual_size();
        }
    }

    pub fn rotate_cw(&mut self, ctx: &egui::Context) {
        let mut next = self.desired_transform();
        next.rotation = next.rotation.rotate_cw();
        self.request_transform_change(next, ctx);
    }

    pub fn rotate_ccw(&mut self, ctx: &egui::Context) {
        let mut next = self.desired_transform();
        next.rotation = next.rotation.rotate_ccw();
        self.request_transform_change(next, ctx);
    }

    pub fn flip_horizontal(&mut self, ctx: &egui::Context) {
        let mut next = self.desired_transform();
        next.flip_h = !next.flip_h;
        self.request_transform_change(next, ctx);
    }

    pub fn flip_vertical(&mut self, ctx: &egui::Context) {
        let mut next = self.desired_transform();
        next.flip_v = !next.flip_v;
        self.request_transform_change(next, ctx);
    }

    fn request_transform_change(&mut self, new_transform: TransformState, ctx: &egui::Context) {
        let Some((base_id, w, h)) = self
            .active_image
            .as_ref()
            .map(|a| (a.base_render.id, a.metadata.width, a.metadata.height))
        else {
            return;
        };

        let old_transform = self.applied_transform();
        let Ok(_new_ver) = self.transform_tracker.apply_instant(
            &self.session,
            self.navigator.current().map(PathBuf::as_path),
            base_id,
            new_transform,
        ) else {
            return;
        };

        let req_id = crate::startup_prof::next_request_id();
        self.active_req_id = req_id;
        self.active_req_drawn = false;
        crate::startup_prof::mark_req(req_id, "gpu_transform_applied");

        // Bind a fresh PaintFrameKey for the new transform_version while reusing the exact same
        // underlying base GPU texture (0 pixel copies, 0 worker threads, 0 texture uploads!).
        self.zoom_anim.cancel();
        let paint_key = self.current_paint_frame_key(base_id);
        self.session.set_active_frame_state(paint_key);

        if matches!(
            self.viewport.fit_mode,
            FitMode::FitToWindow | FitMode::FitWidth
        ) {
            let (ew, eh) = new_transform.effective_dimensions(w, h);
            if self.viewport.fit_mode == FitMode::FitWidth {
                let (vw, vh) = self.effective_canvas_size();
                self.viewport.set_fit_width_dpi(
                    ew as f32,
                    eh as f32,
                    vw,
                    vh,
                    self.pixels_per_point,
                );
            } else {
                self.sync_fit_for_dimensions(ew, eh);
            }
        } else {
            self.viewport
                .adjust_pan_for_transform_change(old_transform, new_transform);
        }
        self.bump_visual_revision();
        self.bump_chrome_activity();
        ctx.request_repaint();
    }

    pub fn toggle_animation(&mut self, ctx: &egui::Context) {
        if let Some(delays) = self
            .active_image
            .as_ref()
            .filter(|a| a.metadata.is_animated)
            .map(|a| a.frame_delays_ms.clone())
        {
            let now = Instant::now();
            self.animation_playing = !self.animation_playing;
            self.anim_clock
                .set_playing(self.animation_playing, &delays, now);
            if self.animation_playing && delays.len() > 1 {
                let delay_ms = delays
                    .get(self.current_frame % delays.len())
                    .copied()
                    .unwrap_or(80)
                    .max(16);
                ctx.request_repaint_after(Duration::from_millis(delay_ms as u64));
            }
        } else {
            self.fit_to_window();
        }
    }

    pub fn toggle_checkerboard(&mut self) {
        self.show_checkerboard = !self.show_checkerboard;
        self.config.show_checkerboard = self.show_checkerboard;
        self.config.save();
    }

    pub fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.theme_mode = self.theme_mode.toggle();
        self.config.dark_mode = self.theme_mode == ThemeMode::Dark;
        self.config.save();
        apply_egui_theme(ctx, self.theme_mode);
        if let Some(h) = self.hwnd {
            windows_integration::apply_win11_window_style(h, self.theme_mode == ThemeMode::Dark);
        }
    }

    pub fn toggle_info_panel(&mut self) {
        self.show_info_panel = !self.show_info_panel;
        self.config.show_info_panel = self.show_info_panel;
        self.config.save();
        if self.viewport.fit_mode == FitMode::FitToWindow {
            self.fit_to_window();
        }
    }

    pub fn toggle_sort_menu(&mut self) {
        self.show_sort_menu = !self.show_sort_menu;
        self.bump_chrome_activity();
    }

    pub fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        let is_fs = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!is_fs));
    }

    pub fn toggle_fast_standby(&mut self) {
        self.fast_standby = !self.fast_standby;
        self.config.fast_standby = self.fast_standby;
        self.config.save();
        if self.fast_standby {
            if self.tray_handle.is_none() {
                if let Some(tx) = self.ipc_tx.as_ref() {
                    self.tray_handle = Some(TrayHandle::spawn(tx.clone()));
                }
            }
            self.show_toast("⚡ 秒开常驻：开启（关闭窗口缩入托盘，Ctrl+Q 彻底退出）");
        } else {
            self.tray_handle = None;
            self.show_toast("⚡ 秒开常驻：关闭（关闭窗口将直接退出程序）");
        }
    }

    fn update_sort_options(&mut self, opts: SortOptions, ctx: &egui::Context) {
        if let Some(dir) = self.navigator.directory.clone() {
            self.config.set_sort_for_directory(&dir, opts);
            self.config.save();
        }
        let anchor = self
            .session
            .requested_path
            .clone()
            .or_else(|| self.session.displayed_path.clone())
            .or_else(|| self.navigator.current().cloned())
            .or_else(|| self.navigator.directory.clone());

        self.show_sort_menu = false;
        let Some(anchor_path) = anchor else {
            return;
        };

        self.dir_scan_generation = self.dir_scan_generation.wrapping_add(1);
        let scan_gen = self.dir_scan_generation;
        let tx = self.bg_tx.clone();
        let ctx_wake = ctx.clone();
        thread::Builder::new()
            .name("lumina-resort".into())
            .spawn(move || {
                let mut nav = FolderNavigator::default();
                let _ = nav.open_path_with_sort(&anchor_path, opts);
                let _ = tx.send(BgEvent::DirScanDone {
                    scan_gen,
                    nav,
                    first_target: None,
                    from_directory_open: false,
                });
                ctx_wake.request_repaint();
            })
            .ok();
        self.show_toast(format!(
            "已切换排序：{}",
            opts.short_label(opts.sync_explorer)
        ));
    }

    pub fn set_sort_field(&mut self, field: SortField, ctx: &egui::Context) {
        let mut opts = self.navigator.sort_options;
        opts.field = field;
        if self.navigator.synced_from_explorer {
            opts.sync_explorer = false;
        }
        self.update_sort_options(opts, ctx);
    }

    pub fn set_sort_direction(&mut self, dir: SortDirection, ctx: &egui::Context) {
        let mut opts = self.navigator.sort_options;
        opts.direction = dir;
        if self.navigator.synced_from_explorer {
            opts.sync_explorer = false;
        }
        self.update_sort_options(opts, ctx);
    }

    pub fn set_group_by_date(&mut self, group: bool, ctx: &egui::Context) {
        let mut opts = self.navigator.sort_options;
        opts.group_by_date = group;
        if self.navigator.synced_from_explorer {
            opts.sync_explorer = false;
        }
        self.update_sort_options(opts, ctx);
    }

    pub fn toggle_sync_explorer(&mut self, ctx: &egui::Context) {
        let mut opts = self.navigator.sort_options;
        opts.sync_explorer = !opts.sync_explorer;
        self.update_sort_options(opts, ctx);
    }

    pub fn open_file_dialog(&mut self, ctx: &egui::Context) {
        let initial_dir = self.navigator.directory.clone();
        let tx = self.bg_tx.clone();
        let ctx_wake = ctx.clone();
        thread::Builder::new()
            .name("lumina-pick-file".into())
            .spawn(move || {
                if let Some(p) = windows_integration::pick_image_file(initial_dir.as_deref()) {
                    let _ = tx.send(BgEvent::DialogPicked(p));
                    ctx_wake.request_repaint();
                }
            })
            .ok();
    }

    pub fn open_folder_dialog(&mut self, ctx: &egui::Context) {
        let initial_dir = self.navigator.directory.clone();
        let tx = self.bg_tx.clone();
        let ctx_wake = ctx.clone();
        thread::Builder::new()
            .name("lumina-pick-folder".into())
            .spawn(move || {
                if let Some(p) = windows_integration::pick_folder(initial_dir.as_deref()) {
                    let _ = tx.send(BgEvent::DialogPicked(p));
                    ctx_wake.request_repaint();
                }
            })
            .ok();
    }

    pub fn copy_current_image(&mut self) {
        if self.actionable_displayed_path().is_none() {
            return;
        }
        let Some(active) = self.active_image.as_ref() else {
            return;
        };
        let Some((w, h, rgba)) = extract_frame_rgba(
            &active.base_render,
            self.current_frame,
            self.displayed_transform_snapshot(),
        ) else {
            return;
        };
        match windows_integration::copy_image_to_clipboard(w as usize, h as usize, &rgba) {
            Ok(()) => self.show_toast("已复制图片到剪贴板"),
            Err(e) => self.show_toast(e),
        }
    }

    pub fn copy_current_path(&mut self) {
        let Some(path) = self.actionable_displayed_path().map(Path::to_path_buf) else {
            return;
        };
        match windows_integration::copy_text_to_clipboard(&path.display().to_string()) {
            Ok(()) => self.show_toast("已复制文件路径"),
            Err(e) => self.show_toast(e),
        }
    }

    pub fn reveal_in_explorer(&mut self) {
        let Some(path) = self.actionable_displayed_path().map(Path::to_path_buf) else {
            return;
        };
        if let Err(e) = windows_integration::reveal_in_explorer(&path) {
            self.show_toast(e);
        }
    }

    pub fn set_as_wallpaper(&mut self) {
        let Some(path) = self.actionable_displayed_path().map(Path::to_path_buf) else {
            return;
        };
        match windows_integration::set_as_desktop_wallpaper(&path) {
            Ok(()) => self.show_toast("已设为 Windows 桌面壁纸"),
            Err(e) => self.show_toast(e),
        }
    }

    pub fn open_default_apps(&mut self) {
        match windows_integration::open_windows_default_apps() {
            Ok(()) => self.show_toast("已注册到系统打开方式，并打开默认应用设置"),
            Err(e) => self.show_toast(e),
        }
    }

    pub fn delete_current_to_recycle_bin(&mut self, key_is_held: bool, ctx: &egui::Context) {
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
                self.active_load = None;
                let removed = self.cache.remove_path(&outcome.deleted_path);
                self.drop_evicted_textures(removed);
                if let Some(old_act) = self.active_render.take() {
                    self.drop_gpu_textures_for(old_act.id);
                }
                self.active_image = None;

                if let Some(next_path) = outcome.next_path {
                    self.show_toast("已移至 Windows 回收站");
                    self.load_image(next_path, ctx);
                } else {
                    ctx.send_viewport_cmd(ViewportCommand::Title(
                        "Lumina Image Viewer".to_string(),
                    ));
                    self.show_toast("已移至回收站（当前目录已空）");
                }
            }
            Err(DeleteError::Blocked(DeleteBlockReason::KeyHeldRepeat)) => {}
            Err(DeleteError::Blocked(DeleteBlockReason::StillLoading)) => {
                self.show_toast("图片正在加载中，暂不可删除");
            }
            Err(DeleteError::Blocked(DeleteBlockReason::PaintFailed)) => {
                self.show_toast("当前图片绘制失败，暂不可删除");
            }
            Err(DeleteError::Blocked(_)) => {}
            Err(DeleteError::TrashFailed(e)) => self.show_toast(e),
        }
    }

    pub fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_message = Some(msg.into());
        self.toast_expires_at = Some(Instant::now() + Duration::from_millis(2400));
    }

    pub fn bump_chrome_activity(&mut self) {
        self.chrome_visible = true;
        self.last_chrome_activity = Instant::now();
    }

    fn handle_keyboard_and_drops(&mut self, ctx: &egui::Context) {
        // Drag-and-drop files / folders directly onto the window
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if let Some(first_path) = dropped.first().map(|f| f.path().to_path_buf()) {
            self.open_path(&first_path, ctx);
        }

        // Keyboard shortcuts: coalesce multiple navigation presses arriving within the same
        // input frame so navigator position updates live and only the final target dispatches!
        let events = ctx.input(|i| i.events.clone());
        let mut pending_nav_target: Option<PathBuf> = None;
        for ev in events {
            match ev {
                Event::Copy => self.copy_current_image(),
                Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } => {
                    let ctrl = modifiers.ctrl || modifiers.command;
                    let shift = modifiers.shift;

                    match (ctrl, shift, key) {
                        (true, false, Key::O) if !repeat => self.open_file_dialog(ctx),
                        (true, true, Key::O) if !repeat => self.open_folder_dialog(ctx),
                        (true, false, Key::C) if !repeat => self.copy_current_image(),
                        (true, true, Key::C) if !repeat => self.copy_current_path(),
                        (true, false, Key::E) if !repeat => self.reveal_in_explorer(),
                        (true, false, Key::W) if !repeat => self.request_close_or_hide(ctx),
                        (true, false, Key::Q) if !repeat => self.quit_completely(ctx),

                        (false, _, Key::ArrowRight)
                        | (false, false, Key::D)
                        | (false, _, Key::PageDown) => {
                            self.browse_direction = BrowseDirection::Forward;
                            if let Some(p) = self.navigator.next() {
                                pending_nav_target = Some(p);
                            }
                        }
                        (false, _, Key::ArrowLeft)
                        | (false, false, Key::A)
                        | (false, _, Key::PageUp) => {
                            self.browse_direction = BrowseDirection::Backward;
                            if let Some(p) = self.navigator.prev() {
                                pending_nav_target = Some(p);
                            }
                        }
                        (false, _, Key::Home) => {
                            self.browse_direction = BrowseDirection::Forward;
                            if let Some(p) = self.navigator.first() {
                                pending_nav_target = Some(p);
                            }
                        }
                        (false, _, Key::End) => {
                            self.browse_direction = BrowseDirection::Backward;
                            if let Some(p) = self.navigator.last() {
                                pending_nav_target = Some(p);
                            }
                        }

                        (false, _, Key::Plus | Key::Equals) => self.zoom_step(true),
                        (false, _, Key::Minus) => self.zoom_step(false),
                        (false, false, Key::Num0 | Key::F) => self.fit_to_window(),
                        (false, false, Key::W) if !repeat => self.fit_to_width(),
                        (false, false, Key::Num1) => self.set_actual_size(),

                        (false, false, Key::R) => self.rotate_cw(ctx),
                        (false, true, Key::R) => self.rotate_ccw(ctx),
                        (false, false, Key::H) if !repeat => self.flip_horizontal(ctx),
                        (false, false, Key::V) if !repeat => self.flip_vertical(ctx),

                        (false, false, Key::Space) if !repeat => self.toggle_animation(ctx),

                        (false, _, Key::F11) | (false, false, Key::Enter) if !repeat => {
                            self.toggle_fullscreen(ctx)
                        }
                        (false, false, Key::I) if !repeat => self.toggle_info_panel(),
                        (false, false, Key::S) if !repeat => self.toggle_sort_menu(),
                        (false, false, Key::T) if !repeat => self.toggle_checkerboard(),
                        (false, false, Key::L) if !repeat => self.toggle_theme(ctx),
                        (false, false, Key::Delete) => {
                            self.delete_current_to_recycle_bin(repeat, ctx)
                        }
                        (false, _, Key::Escape) => {
                            if self.show_sort_menu {
                                self.show_sort_menu = false;
                            } else if ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
                                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                            } else if self.show_info_panel {
                                self.toggle_info_panel();
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if let Some(target) = pending_nav_target {
            self.load_image(target, ctx);
        }
    }

    fn tick_timers(&mut self, ctx: &egui::Context) {
        let now = Instant::now();

        // 1. Toast auto-expire
        if let Some(exp) = self.toast_expires_at {
            if now >= exp {
                self.toast_message = None;
                self.toast_expires_at = None;
            } else {
                ctx.request_repaint_after(exp.saturating_duration_since(now));
            }
        }

        // 2. Loading badge delayed reveal (only after 120ms so fast switches never flash)
        if self.session.is_loading && self.active_image.is_some() && !self.show_loading_badge {
            if let Some(started) = self.load_started_at {
                let elapsed = now.saturating_duration_since(started);
                if elapsed >= Duration::from_millis(120) {
                    self.show_loading_badge = true;
                } else {
                    ctx.request_repaint_after(Duration::from_millis(120) - elapsed);
                }
            }
        }

        // 3. Auto-hide chrome after 2.2s of pointer inactivity
        let cur_pos = ctx.input(|i| i.pointer.hover_pos());
        if cur_pos != self.last_pointer_pos {
            self.last_pointer_pos = cur_pos;
            if cur_pos.is_some() {
                self.bump_chrome_activity();
            }
        }
        if self.chrome_visible
            && self.active_image.is_some()
            && !self.chrome_hovered
            && !self.show_info_panel
            && !self.show_sort_menu
        {
            let idle = now.saturating_duration_since(self.last_chrome_activity);
            let hide_after = Duration::from_millis(2200);
            if idle >= hide_after {
                self.chrome_visible = false;
            } else {
                ctx.request_repaint_after(hide_after - idle);
            }
        }

        // 4. Interruptible smooth cursor-anchored zoom transition (~80 ms, stops cleanly on settle)
        if self.zoom_anim.tick(&mut self.viewport, now) {
            ctx.request_repaint();
        }

        // 5. Drift-free cumulative-deadline animated GIF / WebP frame advancement (UX-02)
        if self.standby == StandbyPhase::Visible && self.animation_playing {
            let tick_info = self.active_image.as_ref().and_then(|active| {
                if active.metadata.is_animated && active.frame_delays_ms.len() > 1 {
                    self.anim_clock
                        .tick(&active.frame_delays_ms, now)
                        .map(|outcome| (outcome, active.base_render.id))
                } else {
                    None
                }
            });
            if let Some((outcome, base_id)) = tick_info {
                if outcome.advanced {
                    self.current_frame = outcome.frame;
                    let paint_key = self.current_paint_frame_key(base_id);
                    self.session.set_active_frame_state(paint_key);
                }
                ctx.request_repaint_after(outcome.repaint_after);
            }
        }
    }
}

impl eframe::App for LuminaApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        ViewerPalette::for_mode(self.theme_mode).clear_color_rgba()
    }

    /// Runs before `ui()`, AND runs even when the window is hidden in tray standby whenever
    /// `egui_ctx.request_repaint()` is triggered by IPC, Tray, or background workers!
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Handle native OS close button / Alt+F4
        if ctx.input(|i| i.viewport().close_requested()) {
            self.request_close_or_hide(ctx);
        }

        // Drain IPC BEFORE finalizing HidingAfterSwap so a rapid close+reopen (e.g. 10ms)
        // cancels the pending hide and smoothly wakes the new image instead.
        self.drain_ipc(ctx);

        // Complete hide AFTER blank frame has swapped into OpenGL surface
        if self.standby == StandbyPhase::HidingAfterSwap {
            self.standby = StandbyPhase::Hidden;
            if let Some(hwnd) = self.hwnd {
                windows_integration::hide_window_hwnd(hwnd);
                windows_integration::set_window_cloaked(hwnd, false);
            }
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            match self.standby_trim_policy {
                StandbyTrimPolicy::Immediate => {
                    self.standby_trim_at = None;
                    windows_integration::trim_process_working_set();
                }
                StandbyTrimPolicy::Delayed(delay) => {
                    self.standby_trim_at = Some(Instant::now() + delay);
                    ctx.request_repaint_after(delay);
                }
                StandbyTrimPolicy::Disabled => {
                    self.standby_trim_at = None;
                }
            }
        }

        // Delayed standby working-set trim fires once after sustained idle in system tray
        if self.standby == StandbyPhase::Hidden {
            if let Some(trim_at) = self.standby_trim_at {
                let now = Instant::now();
                if now >= trim_at {
                    self.standby_trim_at = None;
                    windows_integration::trim_process_working_set();
                } else {
                    ctx.request_repaint_after(trim_at.saturating_duration_since(now));
                }
            }
        }

        // Process async decode futures and background worker events
        self.poll_async_loads(ctx);
        self.drain_bg_events(ctx);

        // Handle standby wake fallback & post-swap uncloak
        match self.standby {
            StandbyPhase::WakingDecodeWait {
                was_hidden,
                started,
            } => {
                if started.elapsed() >= Duration::from_millis(180) {
                    self.blank_for_standby = false;
                    if self.session.is_loading {
                        self.show_loading_badge = true;
                    }
                    let rev = self.bump_visual_revision();
                    self.begin_cloaked_reveal(was_hidden, rev, ctx);
                }
            }
            StandbyPhase::WakingPaintCloaked {
                target_rev,
                painted_once,
                started,
            } => {
                if painted_once && self.rendered_revision >= target_rev {
                    crate::startup_prof::mark_req(self.active_req_id, "uncloak_after_painted");
                    self.finish_reveal_uncloak_and_focus(ctx);
                } else if started.elapsed() >= Duration::from_millis(150) {
                    crate::startup_prof::mark_req(self.active_req_id, "uncloak_timeout_150ms");
                    self.finish_reveal_uncloak_and_focus(ctx);
                } else {
                    ctx.request_repaint();
                }
            }
            StandbyPhase::Visible if self.pending_prof_flush => {
                self.pending_prof_flush = false;
                crate::startup_prof::flush_async();
            }
            _ => {}
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Track window inner size for config persistence
        if !ctx.input(|i| {
            i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)
        }) {
            let sz = ctx.content_rect().size();
            if sz.x >= 640.0 && sz.y >= 440.0 {
                self.last_window_size = (sz.x, sz.y);
            }
        }

        // Reset per-frame hover flag before overlays update it
        self.chrome_hovered = false;

        // Keyboard shortcuts & drag-and-drop (skip while blanking for standby)
        if !self.blank_for_standby {
            self.handle_keyboard_and_drops(&ctx);
            self.tick_timers(&ctx);
        }

        let palette = ViewerPalette::for_mode(self.theme_mode);
        let show_chrome = !self.blank_for_standby
            && (self.chrome_visible
                || self.active_image.is_none()
                || self.show_info_panel
                || self.show_sort_menu);

        // Layer 1: Full-viewport edge-to-edge canvas (zero margins)
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(palette.canvas_bg))
            .show(ui, |ui| {
                render_canvas_layer(self, ui, &palette);
            });

        // Layer 2–6: Floating translucent overlays
        if show_chrome {
            render_side_nav_arrows(self, &ctx, &palette);
            render_titlebar(self, &ctx, &palette);
            render_bottom_dock(self, &ctx, &palette);
        }
        if !self.blank_for_standby {
            render_sort_menu(self, &ctx, &palette);
            render_info_panel(self, &ctx, &palette);
            render_toast(self, &ctx, &palette);
            handle_borderless_window_resize(&ctx);
        }

        // Continue requesting repaints ONLY while an interruptible smooth zoom transition is active
        if self.zoom_anim.is_active() {
            ctx.request_repaint();
        }

        // Mark current visual revision as rendered into OpenGL backbuffer
        self.rendered_revision = self.visual_revision;

        // Advance standby swap transitions right after this frame renders
        match self.standby {
            StandbyPhase::HidingBlankFrame => {
                self.standby = StandbyPhase::HidingAfterSwap;
                ctx.request_repaint();
            }
            StandbyPhase::WakingPaintCloaked {
                target_rev,
                painted_once: false,
                started,
            } if self.rendered_revision >= target_rev => {
                crate::startup_prof::mark_req(self.active_req_id, "ui_painted_cloaked_rev");
                self.standby = StandbyPhase::WakingPaintCloaked {
                    target_rev,
                    painted_once: true,
                    started,
                };
                ctx.request_repaint();
            }
            StandbyPhase::Visible if self.pending_prof_flush => {
                // Flush asynchronously right after this frame has been submitted
                self.pending_prof_flush = false;
                crate::startup_prof::flush_async();
            }
            _ => {}
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.tray_handle = None;
        self.gpu_textures.clear();
        self.save_window_size_if_valid();
        crate::startup_prof::flush();
    }
}
