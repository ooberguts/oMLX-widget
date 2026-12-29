// No console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod updater;

use std::path::PathBuf;

use eframe::egui;
use omlx_client::update;

fn main() {
    let mut args = std::env::args_os().skip(1);
    // set when an older copy just replaced itself with this one
    let started_marker: Option<PathBuf> = match args.next() {
        Some(a) if a == update::AFTER_UPDATE => args.next().map(PathBuf::from),
        _ => None,
    };
    if started_marker.is_none() {
        if let Ok(exe) = std::env::current_exe() {
            update::clean_up(&exe);
        }
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("oMLX Client")
        .with_app_id("omlx-client")
        .with_inner_size([440.0, 700.0])
        .with_min_inner_size([360.0, 420.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let updating = started_marker.is_some();
    let result = eframe::run_native(
        "oMLX Client",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, started_marker)))),
    );
    if let Err(e) = result {
        // after an update, exit at once so the old version is put back
        if !updating {
            report_fatal(&format!("oMLX Client could not open its window.\n\n{e}"));
        }
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn report_fatal(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (text, title) = (wide(message), wide("oMLX Client"));
    // SAFETY: both strings are terminated and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

#[cfg(not(windows))]
fn report_fatal(message: &str) {
    eprintln!("{message}");
}
