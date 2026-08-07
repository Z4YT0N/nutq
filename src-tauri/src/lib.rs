//! Nutq — Arabic-first local voice typing for Windows.

pub mod audio;
pub mod engine;
pub mod session;
#[cfg(windows)]
pub mod win;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
