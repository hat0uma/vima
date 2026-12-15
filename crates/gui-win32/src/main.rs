#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod daemon;
#[cfg(windows)]
mod dcomp;
#[cfg(windows)]
mod dwrite;
#[cfg(windows)]
mod grid_cache;
#[cfg(windows)]
mod ime;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod renderer;
#[cfg(windows)]
mod startup_boost;
#[cfg(windows)]
mod webview;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    gui_core::session::process_start();
    match app::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("vima: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The vima Win32 frontend requires Windows.");
}
