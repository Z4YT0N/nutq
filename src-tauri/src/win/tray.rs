//! The notification-area icon.
//!
//! The tray is the only indicator that is always visible — the circle can be behind a window, on
//! another monitor, or hidden entirely when dictating by hotkey — so it carries the recording
//! state as well as the menu.
//!
//! Icons are compiled in as raw premultiplied BGRA rather than PNG, so the binary needs no image
//! decoder at runtime; the conversion happens once, offline.

use anyhow::{anyhow, Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleBitmap, DeleteObject, GetDC, ReleaseDC, HBITMAP,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    SetForegroundWindow, TrackPopupMenu, HICON, ICONINFO, MF_SEPARATOR, MF_STRING,
    TPM_BOTTOMALIGN, TPM_RIGHTALIGN, TPM_RIGHTBUTTON,
};

/// Message the tray posts to our window for mouse activity.
pub const WM_TRAY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 100;

/// Menu command ids.
pub const CMD_SETTINGS: usize = 1;
pub const CMD_HELP: usize = 2;
pub const CMD_RECENTER: usize = 3;
pub const CMD_QUIT: usize = 4;

const ICON_SIZE: i32 = 32;

const IDLE_BGRA: &[u8] = include_bytes!("../../icons/tray-idle.bgra");
const RECORDING_BGRA: &[u8] = include_bytes!("../../icons/tray-recording.bgra");
const BUSY_BGRA: &[u8] = include_bytes!("../../icons/tray-busy.bgra");

/// Which icon the tray is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrayState {
    #[default]
    Idle,
    Recording,
    Busy,
}

impl TrayState {
    fn pixels(self) -> &'static [u8] {
        match self {
            Self::Idle => IDLE_BGRA,
            Self::Recording => RECORDING_BGRA,
            Self::Busy => BUSY_BGRA,
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Idle => "نُطق",
            Self::Recording => "نُطق — بيسمع…",
            Self::Busy => "نُطق — بيفرّغ…",
        }
    }
}

pub struct Tray {
    hwnd: HWND,
    icons: [HICON; 3],
    current: TrayState,
}

impl Tray {
    pub fn create(hwnd: HWND) -> Result<Self> {
        let icons = [
            make_icon(TrayState::Idle.pixels())?,
            make_icon(TrayState::Recording.pixels())?,
            make_icon(TrayState::Busy.pixels())?,
        ];

        let mut data = notify_data(hwnd);
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = icons[0];
        write_tip(&mut data, TrayState::Idle.tooltip());

        unsafe {
            Shell_NotifyIconW(NIM_ADD, &data)
                .ok()
                .context("adding the tray icon")?;
        }

        Ok(Self {
            hwnd,
            icons,
            current: TrayState::Idle,
        })
    }

    pub fn set_state(&mut self, state: TrayState) {
        if state == self.current {
            return;
        }
        self.current = state;
        let mut data = notify_data(self.hwnd);
        data.uFlags = NIF_ICON | NIF_TIP;
        data.hIcon = self.icons[match state {
            TrayState::Idle => 0,
            TrayState::Recording => 1,
            TrayState::Busy => 2,
        }];
        write_tip(&mut data, state.tooltip());
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// Show the context menu at the cursor and return the chosen command, if any.
    pub fn show_menu(&self) -> Option<usize> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, wide("الإعدادات").as_pcwstr());
            let _ = AppendMenuW(menu, MF_STRING, CMD_HELP, wide("مساعدة").as_pcwstr());
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_RECENTER,
                wide("رجّع المكان التلقائي").as_pcwstr(),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, wide("خروج").as_pcwstr());

            let mut pos = POINT::default();
            let _ = GetCursorPos(&mut pos);
            // Documented requirement: without this the menu does not dismiss when the user
            // clicks elsewhere.
            let _ = SetForegroundWindow(self.hwnd);

            let chosen = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RIGHTALIGN | TPM_BOTTOMALIGN
                    | windows::Win32::UI::WindowsAndMessaging::TPM_RETURNCMD,
                pos.x,
                pos.y,
                Some(0),
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            if chosen.0 == 0 {
                None
            } else {
                Some(chosen.0 as usize)
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let data = notify_data(self.hwnd);
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            for icon in self.icons {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn write_tip(data: &mut NOTIFYICONDATAW, text: &str) {
    let encoded: Vec<u16> = text.encode_utf16().take(data.szTip.len() - 1).collect();
    data.szTip[..encoded.len()].copy_from_slice(&encoded);
    data.szTip[encoded.len()] = 0;
}

/// Build an HICON from 32×32 premultiplied BGRA.
fn make_icon(pixels: &[u8]) -> Result<HICON> {
    if pixels.len() != (ICON_SIZE * ICON_SIZE * 4) as usize {
        return Err(anyhow!("icon data is the wrong size"));
    }
    unsafe {
        let colour: HBITMAP = CreateBitmap(
            ICON_SIZE,
            ICON_SIZE,
            1,
            32,
            Some(pixels.as_ptr() as *const core::ffi::c_void),
        );
        if colour.is_invalid() {
            return Err(anyhow!("CreateBitmap failed"));
        }
        // A mask is required even for a 32-bit icon; the alpha channel does the real work.
        let screen = GetDC(None);
        let mask = CreateCompatibleBitmap(screen, ICON_SIZE, ICON_SIZE);
        ReleaseDC(None, screen);

        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: colour,
        };
        let icon = CreateIconIndirect(&info).context("CreateIconIndirect")?;
        let _ = DeleteObject(colour.into());
        let _ = DeleteObject(mask.into());
        Ok(icon)
    }
}

/// A NUL-terminated UTF-16 buffer that outlives the call using it.
pub struct Wide(Vec<u16>);

impl Wide {
    pub fn as_pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
}

pub fn wide(s: &str) -> Wide {
    Wide(s.encode_utf16().chain(std::iter::once(0)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_is_exactly_one_32x32_bgra_frame() {
        for state in [TrayState::Idle, TrayState::Recording, TrayState::Busy] {
            assert_eq!(
                state.pixels().len(),
                (ICON_SIZE * ICON_SIZE * 4) as usize,
                "{state:?}"
            );
        }
    }

    #[test]
    fn each_state_has_its_own_icon_and_tooltip() {
        let states = [TrayState::Idle, TrayState::Recording, TrayState::Busy];
        for (i, a) in states.iter().enumerate() {
            for b in &states[i + 1..] {
                assert_ne!(a.pixels(), b.pixels(), "{a:?} and {b:?} look identical");
                assert_ne!(a.tooltip(), b.tooltip(), "{a:?} and {b:?} read identically");
            }
        }
    }

    #[test]
    fn a_tooltip_is_nul_terminated_and_fits() {
        let mut data = notify_data(HWND(std::ptr::null_mut()));
        write_tip(&mut data, "نُطق — بيسمع…");
        let end = data.szTip.iter().position(|&c| c == 0).expect("terminated");
        assert_eq!(String::from_utf16_lossy(&data.szTip[..end]), "نُطق — بيسمع…");
    }

    #[test]
    fn an_over_long_tooltip_is_truncated_rather_than_overflowing() {
        let mut data = notify_data(HWND(std::ptr::null_mut()));
        write_tip(&mut data, &"ا".repeat(500));
        assert_eq!(*data.szTip.last().unwrap(), 0);
    }

    #[test]
    fn wide_strings_are_nul_terminated() {
        let w = wide("مساعدة");
        assert_eq!(*w.0.last().unwrap(), 0);
        assert_eq!(w.0.len(), "مساعدة".encode_utf16().count() + 1);
    }
}
