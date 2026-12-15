//! Query Desk: a native desktop client for Microsoft SQL Server (macOS, Windows, Linux).

// No extra console window next to the app on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod activity;
mod app;
mod crash;
mod db;
mod dialogs;
mod docs;
mod editor;
mod explorer;
mod genscripts;
mod grid;
mod intellisense;
mod jobs;
mod keychain;
mod live_features;
mod perms;
mod plan;
mod profiler;
mod props;
mod reports;
mod registry;
mod sample;
mod scripts;
mod sql;
mod sqlcmd;
mod ssms_import;
mod task;
mod tls_compat;
mod transfer;
mod ui;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use eframe::egui;

fn main() -> eframe::Result<()> {
    tls_compat::install();
    crash::install();
    let args: Vec<String> = std::env::args().collect();
    let shot_path = args
        .iter()
        .position(|a| a == "--screenshot")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);
    let shooting = shot_path.is_some();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Query Desk")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([760.0, 480.0]);
    if shooting {
        viewport = viewport.with_active(false);
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }

    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    if shooting {
        // Don't keep or restore state from a person's real session while taking a picture.
        options.persist_window = false;
        #[cfg(target_os = "macos")]
        {
            options.event_loop_builder = Some(Box::new(|builder| {
                use winit::platform::macos::EventLoopBuilderExtMacOS;
                builder.with_activate_ignoring_other_apps(false);
            }));
        }
    }

    eframe::run_native(
        "Query Desk",
        options,
        Box::new(move |cc| {
            let shot = shot_path.map(|path| app::Shot { path, requested: false, done: Arc::new(AtomicBool::new(false)) });
            Ok(Box::new(app::App::new(cc, shot)))
        }),
    )
}
