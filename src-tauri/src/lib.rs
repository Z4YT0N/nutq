//! Nutq — Arabic-first local voice typing for Windows.

pub mod app;
pub mod audio;
pub mod engine;
pub mod session;
pub mod settings;
#[cfg(windows)]
pub mod win;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, State};

use crate::app::App;
use crate::session::{InitiationMode, Intent};
use crate::settings::Settings;

#[tauri::command]
fn toggle_record(app: State<'_, App>) {
    // The UI does not track whether a recording is running — the machine does. Sending both
    // intents is safe because each is ignored in the state where it does not apply.
    app.send(Intent::StopRequested(InitiationMode::Pill));
    app.send(Intent::StartRequested(InitiationMode::Pill));
}

/// Lets the webview write into the same log as the core, so frontend and backend timelines can
/// be read against each other.
#[tauri::command]
fn ui_log(message: String) {
    tracing::info!(target: "nutq_lib::ui", "{message}");
}

/// The webview has started dragging the circle, so stop repositioning it.
#[tauri::command]
fn pin_pill(app: State<'_, App>) {
    app.pin();
}

#[tauri::command]
fn dismiss_pill(app: State<'_, App>) {
    app.send(Intent::Cancel);
}

#[cfg(windows)]
fn pill_hwnd(handle: &AppHandle) -> isize {
    handle
        .get_webview_window("pill")
        .and_then(|w| w.hwnd().ok())
        .map(|h| h.0 as isize)
        .unwrap_or(0)
}

#[tauri::command]
fn copy_transcript(text: String, app: State<'_, App>) -> Result<(), String> {
    #[cfg(windows)]
    {
        // Deliberately a plain clipboard write rather than the paste helper: the user asked for
        // a copy, so nothing should be restored over it a moment later.
        crate::win::inject::copy_to_clipboard(&text, pill_hwnd(app.handle()))
            .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = (text, app);
        Ok(())
    }
}

#[tauri::command]
fn paste_transcript(text: String, app: State<'_, App>) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::win::inject::paste_via_clipboard(&text, pill_hwnd(app.handle()))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = (text, app);
        Ok(())
    }
}

#[tauri::command]
fn get_settings(app: State<'_, App>) -> Settings {
    app.settings()
}

#[tauri::command]
fn set_settings(next: Settings, app: State<'_, App>) -> Result<(), String> {
    app.update_settings(next).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_window(label: String, handle: AppHandle) -> Result<(), String> {
    if let Some(window) = handle.get_webview_window(&label) {
        window.show().map_err(|e| e.to_string())?;
        window.set_focus().map_err(|e| e.to_string())?;
        return Ok(());
    }
    // Settings and help are ordinary windows: they *should* activate, unlike the pill.
    tauri::WebviewWindowBuilder::new(&handle, &label, tauri::WebviewUrl::App("index.html".into()))
        .title(match label.as_str() {
            "settings" => "إعدادات نُطق",
            "help" => "مساعدة",
            _ => "Nutq",
        })
        .inner_size(560.0, 640.0)
        .resizable(true)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    init_logging();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            toggle_record,
            pin_pill,
            ui_log,
            dismiss_pill,
            copy_transcript,
            paste_transcript,
            get_settings,
            set_settings,
            open_window,
        ])
        .setup(|tauri_app| {
            let handle = tauri_app.handle().clone();

            // The pill must be non-activating before it is ever shown: taking focus even once
            // destroys the caret it exists to type into.
            #[cfg(windows)]
            {
                let hwnd = pill_hwnd(&handle);
                if hwnd != 0 {
                    if let Err(e) = crate::win::overlay::make_non_activating(hwnd) {
                        tracing::error!("could not make the pill non-activating: {e:#}");
                    }
                    // Only now can the window actually reach its configured size: it was
                    // created before the subclass could lift Windows' ~132 px minimum width.
                    if let Some(pill) = handle.get_webview_window("pill") {
                        let side = crate::win::overlay::PILL_LOGICAL_SIZE;
                        if let Err(e) = pill.set_size(tauri::LogicalSize::new(side, side)) {
                            tracing::error!("could not resize the pill: {e:#}");
                        }
                    }
                }
            }

            build_tray(&handle)?;

            match crate::app::start(handle.clone()) {
                Ok(app) => {
                    tauri_app.manage(app);
                }
                Err(e) => {
                    tracing::error!("failed to start: {e:#}");
                    return Err(e.into());
                }
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

fn build_tray(handle: &AppHandle) -> tauri::Result<()> {
    let settings = MenuItem::with_id(handle, "settings", "الإعدادات", true, None::<&str>)?;
    let help = MenuItem::with_id(handle, "help", "مساعدة", true, None::<&str>)?;
    let recenter = MenuItem::with_id(
        handle,
        "recenter",
        "رجّع المكان التلقائي",
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(handle, "quit", "خروج", true, None::<&str>)?;
    let menu = Menu::with_items(handle, &[&settings, &help, &recenter, &quit])?;

    // A purpose-drawn 32 px glyph rather than the 128 px app icon: Windows renders the tray at
    // 16 px, and downscaling a detailed logo there just produces mush.
    let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray-idle.png"))
        .expect("the tray icon is compiled in");

    TrayIconBuilder::with_id("nutq")
        .icon(icon)
        .icon_as_template(false)
        .tooltip("نُطق")
        .menu(&menu)
        .on_menu_event(|handle, event| match event.id().as_ref() {
            "settings" | "help" => {
                let _ = open_window(event.id().as_ref().to_string(), handle.clone());
            }
            "recenter" => {
                if let Some(app) = handle.try_state::<App>() {
                    app.unpin();
                }
            }
            "quit" => handle.exit(0),
            _ => {}
        })
        .build(handle)?;
    Ok(())
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_env("NUTQ_LOG").unwrap_or_else(|_| EnvFilter::new("info"));

    // Logs go to a file: this is a windowed app with no console. Transcripts and audio are never
    // written here — a local dictation tool that logs what you said is not a private one.
    let dir = Settings::config_dir()
        .map(|d| d.join("logs"))
        .unwrap_or_else(|_| std::env::temp_dir().join("nutq"));
    let _ = std::fs::create_dir_all(&dir);

    let writer = tracing_appender::rolling::daily(&dir, "nutq.log");
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .try_init();
}
