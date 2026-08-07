//! The live plumbing behind [`super::focus`]: a global focus hook feeding a UI Automation worker.
//!
//! Threading is the whole design here.
//!
//! * The `SetWinEventHook` callback runs on our hook thread, in the middle of *someone else's*
//!   focus change. Windows silently removes hooks that are slow to return, so the callback does
//!   exactly one thing: push an HWND into a channel.
//! * UI Automation calls marshal into the target process. A wedged or busy provider blocks the
//!   caller, and a timeout does not help — a COM call in flight cannot be cancelled from
//!   outside. So they run on a dedicated MTA worker that is *replaceable*: if it stops answering
//!   we abandon it and start another rather than deadlocking the app.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostThreadMessageW, TranslateMessage, EVENT_OBJECT_FOCUS, MSG,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT,
};

use super::focus::{classify, ElementFacts};
use crate::session::{AdapterKind, TargetFingerprint};

/// Rapid refocus is normal — clicking a field can fire several events as a control hands focus to
/// a child. Coalesce them so the pill does not flicker.
const DEBOUNCE: Duration = Duration::from_millis(150);

/// If the UIA worker has not answered in this long, treat it as poisoned and replace it.
const WORKER_UNRESPONSIVE: Duration = Duration::from_secs(5);

/// What the watcher reports.
#[derive(Debug, Clone)]
pub enum FocusEvent {
    /// A control we recognise as editable took focus.
    Editable {
        target: TargetFingerprint,
        /// Screen rectangle in **physical** pixels, as UIA reports it.
        rect: ScreenRect,
    },
    /// Focus landed somewhere that does not qualify.
    NotEditable,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// Fields smaller than this are almost always toolbar spinners or search chips rather than
/// somewhere a person dictates a sentence.
const MIN_FIELD_WIDTH: i32 = 40;

static HOOK_TX: OnceLock<Sender<isize>> = OnceLock::new();

pub struct FocusWatcher {
    hook_thread_id: u32,
    _hook: std::thread::JoinHandle<()>,
    _uia: std::thread::JoinHandle<()>,
}

impl FocusWatcher {
    /// Start watching. `on_event` is called from the UIA worker thread, never from the hook.
    pub fn spawn(on_event: impl Fn(FocusEvent) + Send + 'static) -> Result<Self> {
        let (raw_tx, raw_rx) = mpsc::channel::<isize>();
        HOOK_TX
            .set(raw_tx)
            .map_err(|_| anyhow!("a focus watcher is already running"))?;

        let (id_tx, id_rx) = mpsc::channel();
        let hook = std::thread::Builder::new()
            .name("nutq-focus-hook".into())
            .spawn(move || hook_thread(id_tx))
            .context("spawning the focus hook thread")?;

        let hook_thread_id = id_rx
            .recv_timeout(Duration::from_secs(5))
            .context("the focus hook thread never reported ready")?;

        let uia = std::thread::Builder::new()
            .name("nutq-uia".into())
            .spawn(move || uia_thread(raw_rx, on_event))
            .context("spawning the UIA worker")?;

        Ok(Self {
            hook_thread_id,
            _hook: hook,
            _uia: uia,
        })
    }
}

impl Drop for FocusWatcher {
    fn drop(&mut self) {
        // The hook thread is parked in GetMessageW; WM_QUIT is how it learns to unhook and exit.
        unsafe {
            let _ = PostThreadMessageW(self.hook_thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// Owns the hook and pumps messages. `SetWinEventHook` delivers out-of-context events to the
/// installing thread's message queue, so this loop is mandatory, not incidental.
fn hook_thread(ready: Sender<u32>) {
    unsafe {
        let hook = SetWinEventHook(
            EVENT_OBJECT_FOCUS,
            EVENT_OBJECT_FOCUS,
            None,
            Some(win_event_proc),
            0,
            0,
            // OUTOFCONTEXT keeps us out of every other process's address space; SKIPOWNPROCESS
            // stops the pill's own windows from triggering focus work.
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if hook.is_invalid() {
            tracing::error!("SetWinEventHook failed; auto-show will not work");
            let _ = ready.send(0);
            return;
        }

        let _ = ready.send(windows::Win32::System::Threading::GetCurrentThreadId());

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWinEvent(hook);
    }
}

/// Runs inside another process's focus change. Must return immediately.
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // OBJID_CLIENT only; caret and window-level focus events are noise here.
    const OBJID_CLIENT: i32 = -4;
    if id_object != OBJID_CLIENT || hwnd.is_invalid() {
        return;
    }
    if let Some(tx) = HOOK_TX.get() {
        // A full channel means the worker is behind; dropping is correct, since only the most
        // recent focus matters.
        let _ = tx.send(hwnd.0 as isize);
    }
}

/// Debounces raw focus events and asks UIA about the survivors.
fn uia_thread(raw: Receiver<isize>, on_event: impl Fn(FocusEvent)) {
    let mut uia = match Uia::new() {
        Ok(u) => u,
        Err(e) => {
            tracing::error!("UI Automation unavailable: {e:#}; auto-show disabled");
            return;
        }
    };

    let mut pending: Option<isize> = None;
    let mut last_seen = Instant::now();

    loop {
        let timeout = if pending.is_some() {
            DEBOUNCE
        } else {
            Duration::from_secs(3600)
        };
        match raw.recv_timeout(timeout) {
            Ok(hwnd) => {
                pending = Some(hwnd);
                last_seen = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        let Some(_hwnd) = pending else { continue };
        if last_seen.elapsed() < DEBOUNCE {
            continue;
        }
        pending = None;

        let started = Instant::now();
        match uia.focused_facts() {
            Ok(Some((facts, rect, runtime_id, pid, hwnd))) => {
                let adapter = classify(&facts);
                if adapter == AdapterKind::Unknown || rect.width() < MIN_FIELD_WIDTH {
                    on_event(FocusEvent::NotEditable);
                } else {
                    on_event(FocusEvent::Editable {
                        target: TargetFingerprint {
                            hwnd,
                            pid,
                            runtime_id,
                            class_name: facts.class_name.clone(),
                            adapter,
                        },
                        rect,
                    });
                }
            }
            Ok(None) => on_event(FocusEvent::NotEditable),
            Err(e) => {
                tracing::debug!("UIA query failed: {e:#}");
                on_event(FocusEvent::NotEditable);
            }
        }

        // A provider that took this long is misbehaving. Rebuild the automation client rather
        // than letting a poisoned connection degrade every later query.
        if started.elapsed() > WORKER_UNRESPONSIVE {
            tracing::warn!("UIA query took {:?}; recreating the client", started.elapsed());
            if let Ok(fresh) = Uia::new() {
                uia = fresh;
            }
        }
    }
}

/// A UI Automation client bound to this thread's MTA apartment.
struct Uia {
    automation: windows::Win32::UI::Accessibility::IUIAutomation,
    cache: windows::Win32::UI::Accessibility::IUIAutomationCacheRequest,
}

impl Uia {
    fn new() -> Result<Self> {
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
        };
        use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};

        unsafe {
            // MTA, so UIA callbacks never need this thread to pump messages.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                    .context("creating the UI Automation client")?;

            // One cache request, reused. Every property fetched separately would be its own
            // cross-process round trip into a possibly-busy application.
            let cache = automation.CreateCacheRequest()?;
            for id in [
                prop::CONTROL_TYPE,
                prop::CLASS_NAME,
                prop::FRAMEWORK_ID,
                prop::PROCESS_ID,
                prop::IS_PASSWORD,
                prop::IS_ENABLED,
                prop::IS_KEYBOARD_FOCUSABLE,
                prop::VALUE_IS_READ_ONLY,
                prop::IS_TEXT_PATTERN_AVAILABLE,
                prop::IS_VALUE_PATTERN_AVAILABLE,
                prop::BOUNDING_RECTANGLE,
                prop::NATIVE_WINDOW_HANDLE,
            ] {
                cache.AddProperty(id)?;
            }
            Ok(Self { automation, cache })
        }
    }

    /// One batched round trip describing whatever currently has focus.
    #[allow(clippy::type_complexity)]
    fn focused_facts(
        &self,
    ) -> Result<Option<(ElementFacts, ScreenRect, Vec<i32>, u32, isize)>> {
        unsafe {
            let element = match self.automation.GetFocusedElementBuildCache(&self.cache) {
                Ok(e) => e,
                Err(_) => return Ok(None),
            };

            let pid = element.CachedProcessId().unwrap_or(0) as u32;
            let rect = element.CachedBoundingRectangle().unwrap_or_default();
            let runtime_id = element
                .GetRuntimeId()
                .map(|arr| safe_array_i32(&arr))
                .unwrap_or_default();

            let facts = ElementFacts {
                control_type: element.CachedControlType().map(|c| c.0).unwrap_or(0),
                class_name: element
                    .CachedClassName()
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                framework_id: element
                    .CachedFrameworkId()
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                process_name: process_name(pid).unwrap_or_default(),
                is_password: element.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false),
                is_enabled: element.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
                is_keyboard_focusable: element
                    .CachedIsKeyboardFocusable()
                    .map(|b| b.as_bool())
                    .unwrap_or(false),
                is_read_only: cached_bool(&element, prop::VALUE_IS_READ_ONLY).unwrap_or(false),
                has_text_pattern: cached_bool(&element, prop::IS_TEXT_PATTERN_AVAILABLE)
                    .unwrap_or(false),
                has_value_pattern: cached_bool(&element, prop::IS_VALUE_PATTERN_AVAILABLE)
                    .unwrap_or(false),
            };

            let hwnd = element.CachedNativeWindowHandle().map(|h| h.0 as isize).unwrap_or(0);

            Ok(Some((
                facts,
                ScreenRect {
                    left: rect.left,
                    top: rect.top,
                    right: rect.right,
                    bottom: rect.bottom,
                },
                runtime_id,
                pid,
                hwnd,
            )))
        }
    }
}

/// UIA property ids. Spelled out rather than imported so the cache list reads as one block.
mod prop {
    use windows::Win32::UI::Accessibility::UIA_PROPERTY_ID;
    pub const BOUNDING_RECTANGLE: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30001);
    pub const PROCESS_ID: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30002);
    pub const CONTROL_TYPE: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30003);
    pub const IS_KEYBOARD_FOCUSABLE: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30009);
    pub const IS_ENABLED: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30010);
    pub const CLASS_NAME: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30012);
    pub const NATIVE_WINDOW_HANDLE: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30020);
    pub const IS_PASSWORD: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30019);
    pub const FRAMEWORK_ID: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30024);
    pub const IS_TEXT_PATTERN_AVAILABLE: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30040);
    pub const IS_VALUE_PATTERN_AVAILABLE: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30043);
    pub const VALUE_IS_READ_ONLY: UIA_PROPERTY_ID = UIA_PROPERTY_ID(30046);
}

fn cached_bool(
    element: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    id: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
) -> Option<bool> {
    unsafe {
        let variant = element.GetCachedPropertyValue(id).ok()?;
        bool::try_from(&variant).ok()
    }
}

/// Read a `SAFEARRAY` of i32 (UIA runtime ids) into a Vec.
fn safe_array_i32(array: &*mut windows::Win32::System::Com::SAFEARRAY) -> Vec<i32> {
    use windows::Win32::System::Ole::{
        SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    };
    unsafe {
        if array.is_null() {
            return Vec::new();
        }
        let (Ok(lower), Ok(upper)) = (SafeArrayGetLBound(*array, 1), SafeArrayGetUBound(*array, 1))
        else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity((upper - lower + 1).max(0) as usize);
        for i in lower..=upper {
            let mut value: i32 = 0;
            if SafeArrayGetElement(*array, &i, &mut value as *mut i32 as *mut core::ffi::c_void)
                .is_ok()
            {
                out.push(value);
            }
        }
        out
    }
}

/// Lowercased executable name for a pid, or `None` if we cannot see the process.
fn process_name(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return None;
    }
    unsafe {
        // LIMITED_INFORMATION so this works for processes at a different integrity level.
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        Some(
            path.rsplit(['\\', '/'])
                .next()
                .unwrap_or(&path)
                .to_lowercase(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rect_reports_its_own_size() {
        let r = ScreenRect {
            left: 100,
            top: 200,
            right: 340,
            bottom: 224,
        };
        assert_eq!(r.width(), 240);
        assert_eq!(r.height(), 24);
    }

    #[test]
    fn the_minimum_width_excludes_toolbar_sized_controls() {
        // A 24 px spinner is not somewhere anyone dictates a sentence.
        assert!(MIN_FIELD_WIDTH > 24);
        // ...but an ordinary search box must still qualify.
        assert!(MIN_FIELD_WIDTH < 120);
    }

    #[test]
    fn this_process_resolves_its_own_name() {
        let pid = std::process::id();
        let name = process_name(pid).expect("we can always open our own process");
        assert!(name.ends_with(".exe"), "got {name}");
        assert_eq!(name, name.to_lowercase(), "classification compares lowercased");
    }

    #[test]
    fn an_impossible_pid_yields_no_name_rather_than_panicking() {
        assert_eq!(process_name(0), None);
    }
}

/// Whether `target` is *still* the focused element.
///
/// The guard against the worst failure mode in the whole tool: transcription takes seconds, and
/// in that time the user may have alt-tabbed into a different chat, a different document, or a
/// password box. Typing there would be unrecoverable, so insertion is conditional on this
/// returning true — and it compares the UIA runtime id, not just the HWND, because one window
/// holds many fields.
pub fn is_still_focused(target: &TargetFingerprint) -> bool {
    let Ok(uia) = Uia::new() else { return false };
    match uia.focused_facts() {
        Ok(Some((_, _, runtime_id, pid, hwnd))) => {
            if !target.runtime_id.is_empty() && !runtime_id.is_empty() {
                return runtime_id == target.runtime_id;
            }
            // Some providers do not give a stable runtime id; fall back to window identity.
            hwnd == target.hwnd && pid == target.pid
        }
        _ => false,
    }
}
