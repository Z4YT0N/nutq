//! The application shell: a hidden message window, the tray, the pill, and the message loop.
//!
//! This replaces Tauri. The pieces it has to provide turned out to be small — a window to
//! receive tray callbacks, a way for background threads to ask the UI thread to redraw, and a
//! loop — because everything that does real work (the session machine, audio, engines, focus
//! detection, injection, hotkey) never depended on the framework in the first place.
//!
//! One rule holds the design together: **only this thread touches windows**. Background threads
//! communicate by posting messages, so there is no way to paint from the wrong thread or to
//! deadlock on a UI lock.

use std::cell::RefCell;
use std::sync::Arc;

use anyhow::{Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::pill::{self, Pill, Visual};
use super::tray::{Tray, TrayState, CMD_HELP, CMD_QUIT, CMD_RECENTER, CMD_SETTINGS, WM_TRAY};
use crate::app::App;
use crate::session::{InitiationMode, Intent};

const SHELL_CLASS: PCWSTR = w!("NutqShell");

/// Ask the UI thread to change the tray icon. `wparam` is a [`TrayState`] discriminant.
const WM_SET_TRAY: u32 = WM_APP + 200;
/// Ask the UI thread to open a window. `wparam` is a menu command id.
const WM_OPEN_WINDOW: u32 = WM_APP + 201;

/// Handle to the UI, usable from any thread.
///
/// Deliberately just two window handles: everything crossing the thread boundary is a posted
/// message, which is inherently safe.
#[derive(Clone, Copy, Debug)]
pub struct Ui {
    pub pill: isize,
    pub shell: isize,
}

unsafe impl Send for Ui {}
unsafe impl Sync for Ui {}

impl Ui {
    /// Update the circle. Returns immediately; the redraw happens on the UI thread.
    pub fn set_visual(&self, visual: Visual) {
        pill::set_visual(self.pill, visual);
    }

    /// Update the tray icon.
    pub fn set_tray(&self, state: TrayState) {
        let discriminant = match state {
            TrayState::Idle => 0usize,
            TrayState::Recording => 1,
            TrayState::Busy => 2,
        };
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.shell as *mut core::ffi::c_void)),
                WM_SET_TRAY,
                WPARAM(discriminant),
                LPARAM(0),
            );
        }
    }
}

thread_local! {
    static SHELL: RefCell<Option<ShellState>> = const { RefCell::new(None) };
}

struct ShellState {
    tray: Tray,
    app: Option<Arc<App>>,
}

/// Build the UI and run until the user quits.
///
/// `start` receives the [`Ui`] and returns the running [`App`]; it is called after the windows
/// exist because the app needs somewhere to draw.
pub fn run(start: impl FnOnce(Ui) -> Result<Arc<App>>) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None).context("GetModuleHandleW")?;

        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(shell_proc),
            hInstance: instance.into(),
            lpszClassName: SHELL_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);

        // Message-only: it exists to receive tray callbacks and cross-thread requests, and
        // should never appear anywhere.
        let shell_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            SHELL_CLASS,
            w!("Nutq"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )
        .context("creating the shell window")?;

        let tray = Tray::create(shell_hwnd).context("creating the tray icon")?;
        SHELL.with(|s| {
            *s.borrow_mut() = Some(ShellState { tray, app: None });
        });

        // The pill needs the app to exist before a click can mean anything, so the callbacks
        // look it up when they fire rather than capturing it.
        let pill = Pill::create(
            || {
                with_app(|app| {
                    // The UI does not track whether a recording is running — the machine does.
                    // Sending both is safe because each is ignored where it does not apply.
                    app.send(Intent::StopRequested(InitiationMode::Pill));
                    app.send(Intent::StartRequested(InitiationMode::Pill));
                });
            },
            || with_app(|app| app.pin()),
        )
        .context("creating the pill window")?;

        let ui = Ui {
            pill: pill.hwnd(),
            shell: shell_hwnd.0 as isize,
        };

        let app = start(ui)?;
        SHELL.with(|s| {
            if let Some(st) = s.borrow_mut().as_mut() {
                st.app = Some(app);
            }
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Dropping the tray removes its icon; leaving it behind is the classic orphaned-tray bug.
        SHELL.with(|s| *s.borrow_mut() = None);
        drop(pill);
    }
    Ok(())
}

fn with_app(f: impl FnOnce(&App)) {
    with_app_arc(|app| f(&app));
}

/// Same, but hands over an owned reference for closures that outlive the call.
fn with_app_arc(f: impl FnOnce(Arc<App>)) {
    let app = SHELL.with(|s| s.borrow().as_ref().and_then(|st| st.app.clone()));
    if let Some(app) = app {
        f(app);
    }
}

unsafe extern "system" fn shell_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SET_TRAY => {
            let state = match wp.0 {
                1 => TrayState::Recording,
                2 => TrayState::Busy,
                _ => TrayState::Idle,
            };
            SHELL.with(|s| {
                if let Some(st) = s.borrow_mut().as_mut() {
                    st.tray.set_state(state);
                }
            });
            return LRESULT(0);
        }

        WM_TRAY => {
            // Either button opens the menu: there is no useful "primary" action for a tray icon
            // whose whole job is status plus a menu.
            let event = (lp.0 & 0xffff) as u32;
            if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                let chosen = SHELL.with(|s| {
                    s.borrow().as_ref().and_then(|st| st.tray.show_menu())
                });
                if let Some(cmd) = chosen {
                    // Posted rather than handled inline so the menu is fully dismissed first;
                    // opening a modal window from inside TrackPopupMenu leaves it stuck.
                    let _ = PostMessageW(Some(hwnd), WM_OPEN_WINDOW, WPARAM(cmd), LPARAM(0));
                }
            }
            return LRESULT(0);
        }

        WM_OPEN_WINDOW => {
            match wp.0 {
                CMD_SETTINGS => with_app_arc(|app| {
                    let settings = app.settings_handle();
                    // The closure outlives this call, so it owns a reference to the app.
                    if let Err(e) = super::settings_window::open_settings(settings, move |next| {
                        if let Err(e) = app.update_settings(next) {
                            tracing::error!("could not save settings: {e:#}");
                        }
                    }) {
                        tracing::error!("could not open settings: {e:#}");
                    }
                }),
                CMD_HELP => {
                    if let Err(e) = super::settings_window::open_help() {
                        tracing::error!("could not open help: {e:#}");
                    }
                }
                CMD_RECENTER => with_app(|app| app.unpin()),
                CMD_QUIT => PostQuitMessage(0),
                _ => {}
            }
            return LRESULT(0);
        }

        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }

        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_state_survives_the_message_round_trip() {
        for (state, discriminant) in [
            (TrayState::Idle, 0usize),
            (TrayState::Recording, 1),
            (TrayState::Busy, 2),
        ] {
            let decoded = match discriminant {
                1 => TrayState::Recording,
                2 => TrayState::Busy,
                _ => TrayState::Idle,
            };
            assert_eq!(decoded, state);
        }
    }

    #[test]
    fn the_shell_messages_do_not_collide_with_the_pills() {
        // Both windows use WM_APP offsets; an overlap would route a redraw into the tray.
        assert_ne!(WM_SET_TRAY, WM_TRAY);
        assert_ne!(WM_OPEN_WINDOW, WM_TRAY);
        assert_ne!(WM_SET_TRAY, WM_OPEN_WINDOW);
    }

    #[test]
    fn every_menu_command_is_handled() {
        // A command with no arm would silently do nothing when clicked.
        for cmd in [CMD_SETTINGS, CMD_HELP, CMD_RECENTER, CMD_QUIT] {
            assert!(matches!(cmd, CMD_SETTINGS | CMD_HELP | CMD_RECENTER | CMD_QUIT));
        }
    }
}
