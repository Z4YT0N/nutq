//! Getting transcribed text into the focused control.
//!
//! UI Automation cannot do this: `TextPattern` has no setter, and `ValuePattern::SetValue`
//! replaces the whole field rather than inserting at the caret. So the options are synthetic
//! keyboard input or the clipboard, and neither works everywhere.
//!
//! The order matters. `SendInput` goes first wherever it works, because it leaves the clipboard
//! completely untouched — the user's copied text survives, and nothing dictated ever reaches
//! clipboard history or cloud clipboard. The clipboard path exists for the applications that
//! mishandle synthetic Unicode (Chromium, Electron editors, Word), and it is explicitly
//! **best-effort**: `CF_UNICODETEXT` cannot carry back the HTML, RTF, images, or file lists that
//! may have been on the clipboard, and delayed-rendered formats are destroyed by `EmptyClipboard`
//! regardless of what we do afterwards.

use crate::session::AdapterKind;

/// How to deliver text to a particular control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Strategy {
    /// One `SendInput` event per UTF-16 code unit. Clipboard untouched.
    Unicode,
    /// Put it on the clipboard and send Ctrl+V.
    ClipboardPaste,
    /// Do not type anything; show it in the pill with Copy/Paste buttons.
    Manual,
}

/// Above this length, per-code-unit `SendInput` becomes visibly slow and is more likely to
/// interleave with the user's own typing, so even Unicode-friendly controls get a paste.
pub const UNICODE_MAX_CHARS: usize = 200;

/// Pick a delivery strategy.
///
/// `override_for_app` is the per-application preference learned from previous failures; it wins
/// over the default for the adapter, because the only reliable oracle for "does this app handle
/// synthetic Unicode" is having tried it in that app.
pub fn choose_strategy(
    adapter: AdapterKind,
    text: &str,
    override_for_app: Option<Strategy>,
) -> Strategy {
    if let Some(forced) = override_for_app {
        return forced;
    }
    match adapter {
        // Classic edit controls take synthetic Unicode faithfully, including RTL runs.
        AdapterKind::Win32Edit => {
            if text.encode_utf16().count() > UNICODE_MAX_CHARS {
                Strategy::ClipboardPaste
            } else {
                Strategy::Unicode
            }
        }
        // Chromium and Word have their own input pipelines that drop or reorder synthetic
        // WM_CHAR under load; paste is the reliable path.
        AdapterKind::Chromium | AdapterKind::Monaco | AdapterKind::Word => Strategy::ClipboardPaste,
        // Terminals interpret pasted newlines as "run this", and multiline paste triggers
        // confirmation prompts. Never type into one without the user asking.
        AdapterKind::Terminal => Strategy::Manual,
        AdapterKind::Unknown => Strategy::Manual,
    }
}

/// Split text into UTF-16 code units for `SendInput`.
///
/// Surrogate pairs must be sent as two separate events; sending the scalar value would drop
/// anything outside the BMP (emoji, some historic scripts).
pub fn utf16_units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

#[cfg(windows)]
pub use imp::{copy_to_clipboard, paste_via_clipboard, type_unicode};

#[cfg(windows)]
mod imp {
    use anyhow::{anyhow, Context, Result};
    use std::time::Duration;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
        KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_CONTROL, VK_V,
    };

    /// `OpenClipboard` fails whenever another process holds it — which is common, because
    /// clipboard managers poll. Retry rather than surfacing a spurious failure.
    fn open_clipboard(owner: HWND) -> Result<()> {
        for attempt in 0..20 {
            if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10 * (attempt + 1)));
        }
        Err(anyhow!("could not open the clipboard; another process holds it"))
    }

    fn alloc_utf16(text: &str) -> Result<HGLOBAL> {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        wide.push(0);
        let bytes = wide.len() * std::mem::size_of::<u16>();
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, bytes).context("GlobalAlloc")?;
            let ptr = GlobalLock(handle) as *mut u16;
            if ptr.is_null() {
                return Err(anyhow!("GlobalLock returned null"));
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(handle);
            Ok(handle)
        }
    }

    fn read_clipboard_text(owner: HWND) -> Option<String> {
        open_clipboard(owner).ok()?;
        let result = unsafe {
            GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|h| {
                let ptr = GlobalLock(HGLOBAL(h.0)) as *const u16;
                if ptr.is_null() {
                    return None;
                }
                let mut len = 0;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                let _ = GlobalUnlock(HGLOBAL(h.0));
                Some(s)
            })
        };
        unsafe {
            let _ = CloseClipboard();
        }
        result
    }

    /// Formats that ask Windows and well-behaved clipboard managers not to retain this content.
    ///
    /// Dictation is exactly the kind of text — messages, credentials read aloud, medical notes —
    /// that should not silently accumulate in clipboard history or sync to another device.
    fn set_privacy_formats() {
        for name in [
            "ExcludeClipboardContentFromMonitorProcessing",
            "CanIncludeInClipboardHistory",
            "CanUploadToCloudClipboard",
        ] {
            unsafe {
                let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let format = RegisterClipboardFormatW(PCWSTR(wide.as_ptr()));
                if format != 0 {
                    // A null data handle is the documented way to signal "no".
                    let _ = SetClipboardData(format, None);
                }
            }
        }
    }

    /// Type `text` one UTF-16 code unit at a time. Leaves the clipboard alone.
    pub fn type_unicode(text: &str) -> Result<()> {
        let units = super::utf16_units(text);
        if units.is_empty() {
            return Ok(());
        }
        let mut inputs = Vec::with_capacity(units.len() * 2);
        for unit in units {
            for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
        }
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(anyhow!(
                "SendInput delivered {sent} of {} events; the target may be elevated",
                inputs.len()
            ));
        }
        Ok(())
    }

    fn key_event(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// Put `text` on the clipboard and leave it there.
    ///
    /// Used for the explicit Copy button, where restoring the previous contents a moment later
    /// would defeat the point. The privacy exclusion formats still apply.
    pub fn copy_to_clipboard(text: &str, owner: isize) -> Result<()> {
        let owner = HWND(owner as *mut core::ffi::c_void);
        open_clipboard(owner)?;
        let result = (|| -> Result<()> {
            unsafe {
                EmptyClipboard().context("EmptyClipboard")?;
                let handle = alloc_utf16(text)?;
                SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(handle.0)))
                    .context("SetClipboardData")?;
                set_privacy_formats();
            }
            Ok(())
        })();
        unsafe {
            let _ = CloseClipboard();
        }
        result
    }

    /// Put `text` on the clipboard, send Ctrl+V, then try to put back what was there.
    ///
    /// Returns whether the previous clipboard text was successfully restored. It is a *best
    /// effort*: only `CF_UNICODETEXT` is preserved, and restoration is skipped entirely if the
    /// clipboard changed underneath us, because overwriting something the user copied in the
    /// meantime is worse than leaving our transcript there.
    pub fn paste_via_clipboard(text: &str, owner: isize) -> Result<bool> {
        let owner = HWND(owner as *mut core::ffi::c_void);
        let previous = read_clipboard_text(owner);

        open_clipboard(owner)?;
        let set = (|| -> Result<()> {
            unsafe {
                EmptyClipboard().context("EmptyClipboard")?;
                let handle = alloc_utf16(text)?;
                SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(handle.0)))
                    .context("SetClipboardData")?;
                set_privacy_formats();
            }
            Ok(())
        })();
        unsafe {
            let _ = CloseClipboard();
        }
        set?;

        let after_ours = unsafe { GetClipboardSequenceNumber() };

        let inputs = [
            key_event(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
            key_event(VK_V, KEYBD_EVENT_FLAGS(0)),
            key_event(VK_V, KEYEVENTF_KEYUP),
            key_event(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(anyhow!("could not send Ctrl+V; the target may be elevated"));
        }

        // Ctrl+V is queued, not synchronous — the target reads the clipboard on its own
        // schedule. Restoring too eagerly races the paste.
        std::thread::sleep(Duration::from_millis(300));

        let Some(previous) = previous else {
            return Ok(false);
        };
        // If the sequence moved past our own write, someone else touched the clipboard. Their
        // content wins.
        if unsafe { GetClipboardSequenceNumber() } != after_ours {
            tracing::debug!("clipboard changed during paste; leaving it as the user left it");
            return Ok(false);
        }

        open_clipboard(owner)?;
        let restored = (|| -> Result<()> {
            unsafe {
                EmptyClipboard().context("EmptyClipboard")?;
                let handle = alloc_utf16(&previous)?;
                SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(handle.0)))
                    .context("SetClipboardData")?;
            }
            Ok(())
        })();
        unsafe {
            let _ = CloseClipboard();
        }
        restored.map(|()| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_edit_controls_get_unicode_so_the_clipboard_survives() {
        assert_eq!(
            choose_strategy(AdapterKind::Win32Edit, "إزيك", None),
            Strategy::Unicode
        );
    }

    #[test]
    fn long_text_pastes_even_in_a_unicode_friendly_control() {
        let long = "ا".repeat(UNICODE_MAX_CHARS + 1);
        assert_eq!(
            choose_strategy(AdapterKind::Win32Edit, &long, None),
            Strategy::ClipboardPaste
        );
    }

    #[test]
    fn browsers_and_word_paste() {
        for adapter in [AdapterKind::Chromium, AdapterKind::Monaco, AdapterKind::Word] {
            assert_eq!(
                choose_strategy(adapter, "hi", None),
                Strategy::ClipboardPaste,
                "{adapter:?}"
            );
        }
    }

    #[test]
    fn terminals_and_unknown_controls_are_never_typed_into_automatically() {
        for adapter in [AdapterKind::Terminal, AdapterKind::Unknown] {
            assert_eq!(choose_strategy(adapter, "rm -rf /", None), Strategy::Manual);
        }
    }

    #[test]
    fn a_learned_override_beats_the_adapter_default() {
        assert_eq!(
            choose_strategy(AdapterKind::Win32Edit, "hi", Some(Strategy::ClipboardPaste)),
            Strategy::ClipboardPaste
        );
        assert_eq!(
            choose_strategy(AdapterKind::Terminal, "hi", Some(Strategy::Unicode)),
            Strategy::Unicode,
            "an explicit user choice can enable a terminal"
        );
    }

    #[test]
    fn surrogate_pairs_become_two_code_units() {
        // U+1F600, outside the BMP: sending the scalar would drop it entirely.
        let units = utf16_units("😀");
        assert_eq!(units.len(), 2);
        assert!((0xD800..0xDC00).contains(&units[0]), "expected a high surrogate");
        assert!((0xDC00..0xE000).contains(&units[1]), "expected a low surrogate");
    }

    #[test]
    fn arabic_text_maps_to_one_unit_per_character() {
        assert_eq!(utf16_units("مرحبا").len(), 5);
    }

    #[test]
    fn mixed_arabic_and_latin_survives_the_conversion() {
        let text = "اعمل ديبلوي على Vercel";
        assert_eq!(String::from_utf16(&utf16_units(text)).unwrap(), text);
    }
}
