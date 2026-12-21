#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod folder;
mod image_engine;
mod model;
mod startup_prof;
mod ui;
mod windows_integration;

#[cfg(test)]
pub mod alloc_probe {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    struct PeakTrackingAlloc;

    static TRACKED_TID: AtomicU32 = AtomicU32::new(0);
    static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
    static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
    static PROBE_GUARD: Mutex<()> = Mutex::new(());

    #[inline]
    fn current_tid() -> u32 {
        #[cfg(windows)]
        {
            unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
        }
        #[cfg(not(windows))]
        {
            1
        }
    }

    unsafe impl GlobalAlloc for PeakTrackingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { System.alloc(layout) };
            if !ptr.is_null() {
                let target = TRACKED_TID.load(Ordering::Relaxed);
                if target != 0 && current_tid() == target {
                    let cur =
                        LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
                    PEAK_BYTES.fetch_max(cur, Ordering::Relaxed);
                }
            }
            ptr
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            let target = TRACKED_TID.load(Ordering::Relaxed);
            if target != 0 && current_tid() == target {
                let _ = LIVE_BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(layout.size()))
                });
            }
            unsafe { System.dealloc(ptr, layout) };
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let out = unsafe { System.realloc(ptr, layout, new_size) };
            if !out.is_null() {
                let target = TRACKED_TID.load(Ordering::Relaxed);
                if target != 0 && current_tid() == target {
                    if new_size >= layout.size() {
                        let diff = new_size - layout.size();
                        let cur = LIVE_BYTES.fetch_add(diff, Ordering::Relaxed) + diff;
                        PEAK_BYTES.fetch_max(cur, Ordering::Relaxed);
                    } else {
                        let diff = layout.size() - new_size;
                        let _ =
                            LIVE_BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                                Some(cur.saturating_sub(diff))
                            });
                    }
                }
            }
            out
        }
    }

    #[global_allocator]
    static ALLOC: PeakTrackingAlloc = PeakTrackingAlloc;

    /// Measures the real system heap live-byte peak allocated on the calling thread during `f`.
    pub fn measure_thread_heap_peak<R, F: FnOnce() -> R>(f: F) -> (R, usize) {
        let _lock = PROBE_GUARD.lock().unwrap();
        LIVE_BYTES.store(0, Ordering::SeqCst);
        PEAK_BYTES.store(0, Ordering::SeqCst);
        TRACKED_TID.store(current_tid(), Ordering::SeqCst);
        let result = f();
        let peak = PEAK_BYTES.load(Ordering::SeqCst);
        TRACKED_TID.store(0, Ordering::SeqCst);
        (result, peak)
    }
}

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use crate::config::AppConfig;
use crate::folder::{FolderNavigator, strip_verbatim_prefix};
use crate::image_engine::LoadedImage;
use crate::image_engine::budget::{DecodeBudget, DecodeRole, InflightBudget};
use crate::image_engine::decode::estimate_decoded_frame_bytes;
use crate::image_engine::loader::{LoadKey, run_blocking_preload};
use crate::ui::{LuminaApp, PreloadOutcome, StartupPreload};
use crate::windows_integration::{IpcCommand, async_channel};

struct CliArgs {
    target_path: Option<PathBuf>,
    new_window: bool,
    quit_running: bool,
}

fn parse_cli_args() -> CliArgs {
    let mut new_window = false;
    let mut quit_running = false;
    let mut target_path = None;

    for arg in std::env::args_os().skip(1) {
        if let Some(s) = arg.to_str() {
            if s == "--new-window" || s == "-n" {
                new_window = true;
                continue;
            }
            if s == "--quit" {
                quit_running = true;
                continue;
            }
        }
        if target_path.is_none() {
            target_path = Some(PathBuf::from(arg));
        }
    }

    CliArgs {
        target_path,
        new_window,
        quit_running,
    }
}

/// Starts path resolution, first-image decode, and post-first-image directory scan completely off
/// the main startup thread at T=0ms so neither slow disks nor large directories delay OpenGL/window init.
fn start_parallel_preload(
    initial_path: PathBuf,
    config: AppConfig,
    inflight_budget: InflightBudget,
    req_id: u64,
) -> StartupPreload {
    let (outcome_tx, outcome_rx) = async_channel::<PreloadOutcome>();
    let (nav_tx, nav_rx) = async_channel::<FolderNavigator>();
    let raw_for_worker = initial_path.clone();

    thread::Builder::new()
        .name("lumina-preload-decode".into())
        .spawn(move || {
            startup_prof::mark_req(req_id, "path_check_start");
            let resolved =
                fs::canonicalize(&raw_for_worker).unwrap_or_else(|_| raw_for_worker.clone());
            let normalized = strip_verbatim_prefix(&resolved);
            let is_dir = normalized.is_dir();
            let dir_for_sort = if is_dir {
                normalized.clone()
            } else {
                normalized
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."))
            };
            let sort_opts = config.sort_for_directory(&dir_for_sort);

            if is_dir {
                startup_prof::mark_req(req_id, "path_check_done");
                startup_prof::mark_req(req_id, "dir_scan_start");
                let mut nav = FolderNavigator::default();
                let first_target = nav.open_path_with_sort(&normalized, sort_opts);
                startup_prof::mark_req_detail(
                    req_id,
                    "dir_scan_done",
                    format!("entries={}", nav.len()),
                );
                let _ = outcome_tx.send(PreloadOutcome::Directory { nav, first_target });
                return;
            }

            let key = LoadKey::from_path(normalized.clone());
            startup_prof::mark_req(req_id, "path_check_done");

            // Decode the first image BEFORE kicking off directory enumeration so large directories
            // or slow HDDs never contend with first-image I/O (and directory scan still completes
            // well before OpenGL/window initialization finishes).
            let cfg = inflight_budget.config();
            let est = estimate_decoded_frame_bytes(&normalized).min(cfg.max_single_image_bytes);
            let res = run_blocking_preload(&inflight_budget, est, || {
                LoadedImage::load_from_path_with_budget_prof(
                    &normalized,
                    &cfg,
                    DecodeRole::Foreground,
                    req_id,
                )
            });
            startup_prof::mark_req(req_id, "preload_decode_thread_done");
            let _ = outcome_tx.send(PreloadOutcome::File {
                path: normalized.clone(),
                key,
                result: res,
            });

            // Now enumerate folder order on the same worker (zero extra thread spawn overhead)
            startup_prof::mark_req(req_id, "dir_scan_start");
            let mut nav = FolderNavigator::default();
            let _ = nav.open_path_with_sort(&normalized, sort_opts);
            startup_prof::mark_req_detail(
                req_id,
                "dir_scan_done",
                format!("entries={}", nav.len()),
            );
            let _ = nav_tx.send(nav);
        })
        .ok();

    StartupPreload {
        req_id,
        raw_path: initial_path,
        outcome_rx,
        nav_rx,
    }
}

fn load_embedded_window_icon() -> Option<egui::IconData> {
    const ICON_BYTES: &[u8] = include_bytes!("../assets/app-icon.ico");
    let img = image::load_from_memory_with_format(ICON_BYTES, image::ImageFormat::Ico)
        .ok()?
        .into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() {
    startup_prof::init();
    let cli = parse_cli_args();

    if cli.quit_running {
        let _ = windows_integration::try_quit_existing_instance();
        return;
    }

    // Single-instance reuse: double-clicking another image wakes & loads into the warm instance!
    if !cli.new_window
        && windows_integration::try_forward_to_existing_instance(cli.target_path.as_deref())
    {
        return;
    }
    startup_prof::mark("after_ipc_check");

    let config = AppConfig::load();
    let init_w = config.window_width.clamp(760.0, 2200.0);
    let init_h = config.window_height.clamp(520.0, 1400.0);
    let initial_path = cli.target_path;

    // Shared in-flight decode budget passed to both T=0ms startup preload and LuminaApp
    let inflight_budget = InflightBudget::new(DecodeBudget::default());

    // Kick off path check, image decode & post-decode directory scan at T=0ms off the main thread!
    let startup_req_id = if initial_path.is_some() {
        startup_prof::next_request_id()
    } else {
        0
    };
    let preload = initial_path.clone().map(|p| {
        start_parallel_preload(p, config.clone(), inflight_budget.clone(), startup_req_id)
    });

    let ipc_channel = if !cli.new_window {
        let (tx, rx) = async_channel::<IpcCommand>();
        windows_integration::spawn_ipc_listener(tx.clone());
        Some((tx, rx))
    } else {
        None
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Lumina Image Viewer")
        .with_app_id("LuminaViewer")
        .with_inner_size([init_w, init_h])
        .with_min_inner_size([640.0, 440.0])
        .with_decorations(false)
        .with_resizable(true)
        .with_drag_and_drop(true);
    if let Some(icon) = load_embedded_window_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    let native_options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        centered: true,
        system_font_fallback: true,
        clipboard_shortcuts: false,
        ..Default::default()
    };

    startup_prof::mark_req(startup_req_id, "before_eframe_run");
    if let Err(err) = eframe::run_native(
        "Lumina Image Viewer",
        native_options,
        Box::new(move |cc| {
            startup_prof::mark_req(startup_req_id, "gl_window_ready");
            Ok(Box::new(LuminaApp::new(
                cc,
                initial_path,
                preload,
                inflight_budget,
                ipc_channel,
                config,
            )))
        }),
    ) {
        eprintln!("无法启动 Lumina Image Viewer: {err}");
    }
    startup_prof::flush();
}
