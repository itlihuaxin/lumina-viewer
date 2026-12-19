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

use gpui::{
    App, Bounds, QuitMode, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, prelude::*, px, size,
};

use crate::config::AppConfig;
use crate::folder::{FolderNavigator, strip_verbatim_prefix};
use crate::image_engine::LoadedImage;
use crate::image_engine::budget::{DecodeBudget, DecodeRole, InflightBudget};
use crate::image_engine::decode::estimate_decoded_frame_bytes;
use crate::image_engine::loader::{LoadKey, run_blocking_preload};
use crate::ui::{ImageViewer, StartupPreload};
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

/// Starts decoding the initial image AND scanning its directory at T=0ms on background OS threads
/// so they run completely in parallel with GPUI's DirectWrite + DirectX 11 initialization.
fn start_parallel_preload(
    initial_path: &Path,
    config: &AppConfig,
    inflight_budget: InflightBudget,
) -> Option<StartupPreload> {
    let resolved = fs::canonicalize(initial_path).unwrap_or_else(|_| initial_path.to_path_buf());
    let normalized = strip_verbatim_prefix(&resolved);
    if !normalized.is_file() {
        return None;
    }

    let key = LoadKey::from_path(normalized.clone());
    let (decoded_tx, decoded_rx) = async_channel::<Result<LoadedImage, String>>();
    let decode_path = normalized.clone();
    thread::Builder::new()
        .name("lumina-preload-decode".into())
        .spawn(move || {
            let cfg = inflight_budget.config();
            let est = estimate_decoded_frame_bytes(&decode_path).min(cfg.max_single_image_bytes);
            let res = run_blocking_preload(&inflight_budget, est, || {
                LoadedImage::load_from_path_with_budget(&decode_path, &cfg, DecodeRole::Foreground)
            });
            startup_prof::mark("preload_decode_thread_done");
            let _ = decoded_tx.send(res);
        })
        .ok();

    let dir_for_sort = normalized
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let sort_opts = config.sort_for_directory(&dir_for_sort);
    let (nav_tx, nav_rx) = async_channel::<FolderNavigator>();
    let nav_path = normalized.clone();
    thread::Builder::new()
        .name("lumina-preload-dir".into())
        .spawn(move || {
            let mut nav = FolderNavigator::default();
            let _ = nav.open_path_with_sort(&nav_path, sort_opts);
            startup_prof::mark("preload_dir_thread_done");
            let _ = nav_tx.send(nav);
        })
        .ok();

    Some(StartupPreload {
        path: normalized,
        key,
        decoded_rx,
        nav_rx,
    })
}

fn main() {
    startup_prof::init();
    let cli = parse_cli_args();

    if cli.quit_running {
        let _ = windows_integration::try_quit_existing_instance();
        return;
    }

    // Single-instance reuse: double-clicking another image wakes & loads into the warm instance (<50ms!)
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

    // Shared in-flight decode budget passed to both T=0ms startup preload and ImageViewer
    let inflight_budget = InflightBudget::new(DecodeBudget::default());

    // Kick off image decode & directory scan immediately at T=0ms before GPUI initializes D3D11!
    let preload = initial_path
        .as_deref()
        .and_then(|p| start_parallel_preload(p, &config, inflight_budget.clone()));

    let ipc_channel = if !cli.new_window {
        let (tx, rx) = async_channel::<IpcCommand>();
        windows_integration::spawn_ipc_listener(tx.clone());
        Some((tx, rx))
    } else {
        None
    };

    startup_prof::mark("before_gpui_application");
    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            startup_prof::mark("inside_app_run");
            let bounds = Bounds::centered(None, size(px(init_w), px(init_h)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Lumina Image Viewer".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                window_min_size: Some(size(px(640.0), px(440.0))),
                window_background: WindowBackgroundAppearance::Opaque,
                focus: true,
                show: true,
                is_resizable: true,
                is_minimizable: true,
                app_id: Some("LuminaViewer".to_string()),
                ..Default::default()
            };

            let opening = cx.open_window(options, move |window, cx| {
                startup_prof::mark("inside_open_window_cb");
                let entity = cx.new(|cx| {
                    ImageViewer::new(
                        initial_path,
                        preload,
                        inflight_budget,
                        ipc_channel,
                        config,
                        window,
                        cx,
                    )
                });
                let weak_for_close = entity.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    weak_for_close
                        .update(cx, |viewer, cx| {
                            viewer.handle_window_should_close(window, cx)
                        })
                        .unwrap_or(true)
                });
                startup_prof::mark("after_image_viewer_new");
                entity
            });

            cx.spawn(async move |cx| {
                if let Err(err) = opening.await {
                    eprintln!("无法打开 Lumina 窗口: {err:?}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}
