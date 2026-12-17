#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod folder;
mod image_engine;
mod model;
mod ui;
mod windows_integration;

use std::path::PathBuf;
use std::sync::mpsc;

use gpui::{
    App, Bounds, QuitMode, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, prelude::*, px, size,
};

use crate::config::AppConfig;
use crate::ui::ImageViewer;

struct CliArgs {
    target_path: Option<PathBuf>,
    new_window: bool,
}

fn parse_cli_args() -> CliArgs {
    let mut new_window = false;
    let mut target_path = None;

    for arg in std::env::args_os().skip(1) {
        if let Some(s) = arg.to_str() {
            if s == "--new-window" || s == "-n" {
                new_window = true;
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
    }
}

fn main() {
    let cli = parse_cli_args();

    // Single-instance reuse: double-clicking another image in Explorer focuses & loads into the active window
    if !cli.new_window
        && windows_integration::try_forward_to_existing_instance(cli.target_path.as_deref())
    {
        return;
    }

    let ipc_rx = if !cli.new_window {
        let (tx, rx) = mpsc::channel::<Option<PathBuf>>();
        windows_integration::spawn_ipc_listener(tx);
        Some(rx)
    } else {
        None
    };

    let config = AppConfig::load();
    let init_w = config.window_width.clamp(760.0, 2200.0);
    let init_h = config.window_height.clamp(520.0, 1400.0);
    let initial_path = cli.target_path;

    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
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
                cx.new(|cx| ImageViewer::new(initial_path, ipc_rx, config, window, cx))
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
