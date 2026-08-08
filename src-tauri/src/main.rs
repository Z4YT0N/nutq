// No console window in release; the app lives in the tray.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(e) = nutq_lib::run() {
        tracing::error!("fatal: {e:#}");
        std::process::exit(1);
    }
}
