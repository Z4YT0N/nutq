//! The floating pill window.
//!
//! One requirement dominates: **it must never take focus.** The moment it does, the caret in the
//! text field is gone and there is nowhere left to type. Tauri's `focus: false` is
//! [documented as unreliable on Windows](https://github.com/tauri-apps/tauri/issues/7519), so
//! this does the job at the Win32 level, three ways that each cover a different path to
//! activation:
//!
//! 1. `WS_EX_NOACTIVATE` — the window does not activate when shown or clicked.
//! 2. `WM_MOUSEACTIVATE` → `MA_NOACTIVATE` — belt and braces for the WebView2 child HWND, which
//!    has its own opinions about focus.
//! 3. `SetWindowPos(..., SWP_NOACTIVATE)` to show it, rather than anything that calls
//!    `ShowWindow(SW_SHOW)` underneath.
//!
//! `WS_EX_TOOLWINDOW` additionally keeps it out of Alt+Tab, where a 220 px pill has no business.

use super::watcher::ScreenRect;

/// Pill dimensions, matching `tauri.conf.json`.
pub const PILL_WIDTH: i32 = 220;
pub const PILL_HEIGHT: i32 = 108;

/// Gap between the text field and the pill.
const MARGIN: i32 = 8;

/// Where to put the pill for a given anchor.
///
/// Coordinates are **physical screen pixels** throughout — no logical conversion. UIA reports
/// bounding rectangles in physical pixels, and in a per-monitor-DPI-aware process (which Tauri
/// sets up) `SetWindowPos` takes physical screen coordinates too. Converting between them would
/// double-scale the position on any display that is not at 100%.
pub fn place(anchor: ScreenRect, work_area: ScreenRect) -> (i32, i32) {
    // Prefer just below the field, left-aligned with it: that is where the eye already is, and
    // it does not cover the text being dictated.
    let mut x = anchor.left;
    let mut y = anchor.bottom + MARGIN;

    // Not enough room below — flip above the field.
    if y + PILL_HEIGHT > work_area.bottom {
        y = anchor.top - PILL_HEIGHT - MARGIN;
    }
    // Nor above (a field filling the screen height). Sit inside the bottom edge.
    if y < work_area.top {
        y = (work_area.bottom - PILL_HEIGHT).max(work_area.top);
    }

    // Keep it fully on the monitor horizontally. `max` last so a work area narrower than the
    // pill still yields the left edge rather than a negative offset.
    x = x.min(work_area.right - PILL_WIDTH).max(work_area.left);

    (x, y)
}

#[cfg(windows)]
pub use imp::{hide, make_non_activating, monitor_work_area, move_to, show_without_activating};

#[cfg(windows)]
mod imp {
    use super::{ScreenRect, PILL_HEIGHT, PILL_WIDTH};
    use anyhow::{Context, Result};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO,
        MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE,
        HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        SWP_SHOWWINDOW,
        SW_HIDE, WM_MOUSEACTIVATE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };

    /// Apply every no-activation measure to a window and its WebView child.
    pub fn make_non_activating(hwnd: isize) -> Result<()> {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let wanted = current
                | (WS_EX_NOACTIVATE.0 as isize)
                | (WS_EX_TOOLWINDOW.0 as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);

            // WS_EX_NOACTIVATE alone does not stop a hosted WebView2 from requesting activation
            // when clicked, so answer WM_MOUSEACTIVATE explicitly.
            SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0)
                .ok()
                .context("SetWindowSubclass")?;
        }
        Ok(())
    }

    const SUBCLASS_ID: usize = 0x4E55_5451; // "NUTQ"

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_MOUSEACTIVATE {
            // "Do not activate, and do discard the click" would swallow the mic press; we want
            // the click delivered, just without stealing focus.
            return LRESULT(MA_NOACTIVATE as isize);
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }

    pub fn move_to(hwnd: isize, x: i32, y: i32) -> Result<()> {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .context("SetWindowPos")
        }
    }

    /// Show without activating. Deliberately not Tauri's `show()`, which routes through
    /// `ShowWindow(SW_SHOW)` and will hand the window focus.
    ///
    /// `SWP_NOMOVE` matters as much as the rest: this is called straight after [`move_to`], and
    /// without it the zeros below are taken as a position and the pill jumps to the top-left
    /// corner of the screen instead of appearing beside the text field.
    pub fn show_without_activating(hwnd: isize) -> Result<()> {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .context("SetWindowPos(SHOWWINDOW)")
        }
    }

    pub fn hide(hwnd: isize) {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }

    /// Work area (screen minus taskbar) of the monitor containing `point`, in physical pixels.
    pub fn monitor_work_area(point: (i32, i32)) -> ScreenRect {
        unsafe {
            let monitor = MonitorFromPoint(
                POINT {
                    x: point.0,
                    y: point.1,
                },
                MONITOR_DEFAULTTONEAREST,
            );
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                let RECT {
                    left,
                    top,
                    right,
                    bottom,
                } = info.rcWork;
                ScreenRect {
                    left,
                    top,
                    right,
                    bottom,
                }
            } else {
                // A guess is better than refusing to show the pill at all.
                ScreenRect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                }
            }
        }
    }

    /// Unused today, but the same monitor lookup keyed by window rather than point.
    #[allow(dead_code)]
    pub fn work_area_of_window(hwnd: isize) -> ScreenRect {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(monitor, &mut info);
            ScreenRect {
                left: info.rcWork.left,
                top: info.rcWork.top,
                right: info.rcWork.right,
                bottom: info.rcWork.bottom,
            }
        }
    }

    const _: () = assert!(PILL_WIDTH > 0 && PILL_HEIGHT > 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> ScreenRect {
        ScreenRect {
            left,
            top,
            right,
            bottom,
        }
    }

    /// 1920×1080 with a 40 px taskbar.
    fn screen() -> ScreenRect {
        rect(0, 0, 1920, 1040)
    }

    #[test]
    fn the_pill_sits_below_the_field_when_there_is_room() {
        let (x, y) = place(rect(300, 400, 700, 424), screen());
        assert_eq!(x, 300, "left-aligned with the field");
        assert_eq!(y, 432, "just below it");
    }

    #[test]
    fn it_flips_above_a_field_near_the_bottom_of_the_screen() {
        let anchor = rect(300, 990, 700, 1014);
        let (_, y) = place(anchor, screen());
        assert_eq!(y, 990 - PILL_HEIGHT - 8);
        assert!(y + PILL_HEIGHT <= anchor.top, "must not cover the field");
    }

    #[test]
    fn it_stays_on_screen_at_the_right_edge() {
        let (x, _) = place(rect(1850, 400, 1910, 424), screen());
        assert_eq!(x, 1920 - PILL_WIDTH);
    }

    #[test]
    fn it_stays_on_screen_at_the_left_edge() {
        let (x, _) = place(rect(-50, 400, 200, 424), screen());
        assert_eq!(x, 0);
    }

    #[test]
    fn a_secondary_monitor_at_negative_coordinates_is_handled() {
        // Monitors to the left of the primary have negative x. Clamping must respect that
        // rather than snapping everything back to zero.
        let left_monitor = rect(-1920, 0, 0, 1040);
        let (x, y) = place(rect(-1800, 300, -1400, 324), left_monitor);
        assert_eq!(x, -1800);
        assert_eq!(y, 332);
    }

    #[test]
    fn a_field_taller_than_the_screen_still_yields_an_on_screen_position() {
        // Neither below nor above fits; the pill must land somewhere visible regardless.
        let (_, y) = place(rect(300, 0, 700, 1040), screen());
        assert!(y >= 0 && y + PILL_HEIGHT <= 1040, "y was {y}");
    }

    #[test]
    fn a_work_area_narrower_than_the_pill_does_not_produce_a_negative_x() {
        let tiny = rect(0, 0, 100, 200);
        let (x, _) = place(rect(10, 10, 90, 30), tiny);
        assert_eq!(x, 0, "clamped to the left edge, never off-screen");
    }
}
