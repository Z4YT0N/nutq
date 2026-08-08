//! Settings and help, as ordinary Win32 windows.
//!
//! Built from control tables rather than a resource script: the layout is regular enough that a
//! loop over a description reads better than a `.rc` file, and it keeps everything in one
//! language.
//!
//! Both windows are dark because the pill is, and a white flash from the tray menu would be
//! jarring. Dark mode is two calls — `DwmSetWindowAttribute` for the title bar, and a dark
//! background brush plus `WM_CTLCOLOR*` handling for the controls.

use std::cell::RefCell;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, GetStockObject,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, DEFAULT_GUI_FONT, DT_LEFT, DT_NOPREFIX,
    DT_RTLREADING, DT_WORDBREAK, HBRUSH, HDC, HFONT, HGDIOBJ, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{SetWindowTheme, WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_STATICW};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::engine::Lang;
use crate::settings::{HotkeyMode, Quantization, Settings};
use crate::win::tray::wide;

const SETTINGS_CLASS: PCWSTR = w!("NutqSettings");
const HELP_CLASS: PCWSTR = w!("NutqHelp");

const BG: COLORREF = COLORREF(0x00_1f_1f_1f); // BGR, so this is #1f1f1f
const FG: COLORREF = COLORREF(0x00_ea_e8_e8);
const MUTED: COLORREF = COLORREF(0x00_8a_8a_8a);
const CONTROL_BG: COLORREF = COLORREF(0x00_2b_2b_2b);

/// Control ids. Each maps to exactly one setting.
mod id {
    pub const LANGUAGE: usize = 100;
    pub const QUANT: usize = 101;
    pub const GPU_LAYERS: usize = 102;
    pub const IDLE_UNLOAD: usize = 103;
    pub const HOTKEY_MODE: usize = 104;
    pub const AUTO_SHOW: usize = 105;
    pub const HISTORY: usize = 106;
    pub const LAUNCH: usize = 107;
    pub const BLOCKLIST: usize = 108;
}

thread_local! {
    static SETTINGS_WINDOW: RefCell<Option<SettingsState>> = const { RefCell::new(None) };
    static DARK_BRUSH: RefCell<Option<HBRUSH>> = const { RefCell::new(None) };
}

struct SettingsState {
    hwnd: HWND,
    settings: Arc<RwLock<Settings>>,
    on_change: Box<dyn Fn(Settings)>,
    font: HFONT,
}

fn dark_brush() -> HBRUSH {
    DARK_BRUSH.with(|b| {
        let mut b = b.borrow_mut();
        if b.is_none() {
            *b = Some(unsafe { CreateSolidBrush(BG) });
        }
        b.unwrap()
    })
}

/// Open the settings window, or focus it if it is already open.
pub fn open_settings(
    settings: Arc<RwLock<Settings>>,
    on_change: impl Fn(Settings) + 'static,
) -> Result<()> {
    let existing = SETTINGS_WINDOW.with(|s| s.borrow().as_ref().map(|st| st.hwnd));
    if let Some(hwnd) = existing {
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                return Ok(());
            }
        }
    }

    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(settings_proc),
            hInstance: instance.into(),
            lpszClassName: SETTINGS_CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: dark_brush(),
            ..Default::default()
        };
        RegisterClassExW(&class);

        let title = wide("إعدادات نُطق");
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            SETTINGS_CLASS,
            title.as_pcwstr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            520,
            560,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .context("creating the settings window")?;

        set_dark_titlebar(hwnd);

        let font: HFONT = HFONT(GetStockObject(DEFAULT_GUI_FONT).0);
        SETTINGS_WINDOW.with(|s| {
            *s.borrow_mut() = Some(SettingsState {
                hwnd,
                settings: Arc::clone(&settings),
                on_change: Box::new(on_change),
                font,
            });
        });

        build_controls(hwnd, instance.into(), font, &settings.read().unwrap());
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

/// Windows 10 1809+ honours this for the title bar; older builds ignore it harmlessly.
fn set_dark_titlebar(hwnd: HWND) {
    unsafe {
        let on: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &on as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

struct Row {
    label: &'static str,
    hint: &'static str,
    id: usize,
    kind: Kind,
}

enum Kind {
    Combo(&'static [&'static str]),
    Number,
    Check,
    MultilineText,
}

const ROWS: &[Row] = &[
    Row {
        label: "اللغة",
        hint: "«تلقائي» بيسيب الموديل يمشي مع الخلط بين العربي والإنجليزي",
        id: id::LANGUAGE,
        kind: Kind::Combo(&["تلقائي", "عربي", "إنجليزي"]),
    },
    Row {
        label: "حجم الموديل",
        hint: "Q4 أسرع وبيوفّر 700 ميجا VRAM بنفس الدقة تقريباً",
        id: id::QUANT,
        kind: Kind::Combo(&["Q4 — 1.2 جيجا", "Q8 — 2.1 جيجا"]),
    },
    Row {
        label: "طبقات على الكارت",
        hint: "كل ما قلّت، وفّرت VRAM وبطّأت التفريغ",
        id: id::GPU_LAYERS,
        kind: Kind::Number,
    },
    Row {
        label: "تفريغ الموديل بعد خمول (دقايق)",
        hint: "صفر = يفضل محمّل دايماً",
        id: id::IDLE_UNLOAD,
        kind: Kind::Number,
    },
    Row {
        label: "الاختصار",
        hint: "Left Ctrl + Left Win",
        id: id::HOTKEY_MODE,
        kind: Kind::Combo(&["امسك واتكلم", "دوسة تشغيل / إيقاف"]),
    },
    Row {
        label: "اظهار تلقائي عند الضغط على خانة كتابة",
        hint: "لو قفلته، الاختصار لوحده هو اللي يشغّل التسجيل",
        id: id::AUTO_SHOW,
        kind: Kind::Check,
    },
    Row {
        label: "حفظ سجل بالنصوص",
        hint: "مقفول افتراضياً. الصوت مابيتحفظش أبداً",
        id: id::HISTORY,
        kind: Kind::Check,
    },
    Row {
        label: "التشغيل مع بدء الويندوز",
        hint: "",
        id: id::LAUNCH,
        kind: Kind::Check,
    },
    Row {
        label: "برامج مستثناة",
        hint: "اسم الملف التنفيذي، واحد في كل سطر",
        id: id::BLOCKLIST,
        kind: Kind::MultilineText,
    },
];

fn build_controls(
    parent: HWND,
    instance: windows::Win32::Foundation::HINSTANCE,
    font: HFONT,
    current: &Settings,
) {
    unsafe {
        let mut y = 14;
        for row in ROWS {
            let label = wide(row.label);
            let label_hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                WC_STATICW,
                label.as_pcwstr(),
                WS_CHILD | WS_VISIBLE,
                16,
                y + 3,
                260,
                18,
                Some(parent),
                None,
                Some(instance),
                None,
            )
            .unwrap_or_default();
            SendMessageW(label_hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));

            let control = match row.kind {
                Kind::Combo(items) => {
                    let h = CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        WC_COMBOBOXW,
                        PCWSTR::null(),
                        WS_CHILD
                            | WS_VISIBLE
                            | WS_TABSTOP
                            | WINDOW_STYLE(CBS_DROPDOWNLIST as u32 | CBS_HASSTRINGS as u32),
                        290,
                        y,
                        200,
                        220,
                        Some(parent),
                        Some(HMENU(row.id as *mut core::ffi::c_void)),
                        Some(instance),
                        None,
                    )
                    .unwrap_or_default();
                    for item in items {
                        let text = wide(item);
                        SendMessageW(
                            h,
                            CB_ADDSTRING,
                            Some(WPARAM(0)),
                            Some(LPARAM(text.as_pcwstr().0 as isize)),
                        );
                    }
                    let selected = match row.id {
                        id::LANGUAGE => match current.language {
                            Lang::Auto => 0,
                            Lang::Arabic => 1,
                            Lang::English => 2,
                        },
                        id::QUANT => match current.quantization {
                            Quantization::Q4KM => 0,
                            Quantization::Q8 => 1,
                        },
                        id::HOTKEY_MODE => match current.hotkey_mode {
                            HotkeyMode::Hold => 0,
                            HotkeyMode::Toggle => 1,
                        },
                        _ => 0,
                    };
                    SendMessageW(h, CB_SETCURSEL, Some(WPARAM(selected)), None);
                    h
                }
                Kind::Number => {
                    let value = match row.id {
                        id::GPU_LAYERS => current.gpu_layers.to_string(),
                        id::IDLE_UNLOAD => current.idle_unload_minutes.to_string(),
                        _ => String::new(),
                    };
                    let text = wide(&value);
                    CreateWindowExW(
                        WS_EX_CLIENTEDGE,
                        WC_EDITW,
                        text.as_pcwstr(),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_NUMBER as u32),
                        290,
                        y,
                        80,
                        24,
                        Some(parent),
                        Some(HMENU(row.id as *mut core::ffi::c_void)),
                        Some(instance),
                        None,
                    )
                    .unwrap_or_default()
                }
                Kind::Check => {
                    let h = CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        WC_BUTTONW,
                        PCWSTR::null(),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                        290,
                        y + 2,
                        24,
                        20,
                        Some(parent),
                        Some(HMENU(row.id as *mut core::ffi::c_void)),
                        Some(instance),
                        None,
                    )
                    .unwrap_or_default();
                    let checked = match row.id {
                        id::AUTO_SHOW => current.auto_show,
                        id::HISTORY => current.history_enabled,
                        id::LAUNCH => current.launch_at_login,
                        _ => false,
                    };
                    SendMessageW(
                        h,
                        BM_SETCHECK,
                        Some(WPARAM(if checked { 1 } else { 0 })),
                        None,
                    );
                    h
                }
                Kind::MultilineText => {
                    let text = wide(&current.app_blocklist.join("\r\n"));
                    CreateWindowExW(
                        WS_EX_CLIENTEDGE,
                        WC_EDITW,
                        text.as_pcwstr(),
                        WS_CHILD
                            | WS_VISIBLE
                            | WS_TABSTOP
                            | WS_VSCROLL
                            | WINDOW_STYLE(ES_MULTILINE as u32 | ES_WANTRETURN as u32),
                        290,
                        y,
                        200,
                        76,
                        Some(parent),
                        Some(HMENU(row.id as *mut core::ffi::c_void)),
                        Some(instance),
                        None,
                    )
                    .unwrap_or_default()
                }
            };
            SendMessageW(control, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            // Dark scrollbars and combo drop-downs; ignored on themes that do not support it.
            let _ = SetWindowTheme(control, w!("DarkMode_Explorer"), None);

            if !row.hint.is_empty() {
                let hint = wide(row.hint);
                let hint_hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    WC_STATICW,
                    hint.as_pcwstr(),
                    WS_CHILD | WS_VISIBLE,
                    16,
                    y + 22,
                    260,
                    32,
                    Some(parent),
                    Some(HMENU((9000 + row.id) as *mut core::ffi::c_void)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default();
                SendMessageW(
                    hint_hwnd,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }

            y += match row.kind {
                Kind::MultilineText => 92,
                _ => 56,
            };
        }
    }
}

/// Read every control back and hand the result to the caller.
fn collect_and_save() {
    SETTINGS_WINDOW.with(|s| {
        let b = s.borrow();
        let Some(st) = b.as_ref() else { return };
        let mut next = st.settings.read().unwrap().clone();

        unsafe {
            next.language = match combo_index(st.hwnd, id::LANGUAGE) {
                1 => Lang::Arabic,
                2 => Lang::English,
                _ => Lang::Auto,
            };
            next.quantization = match combo_index(st.hwnd, id::QUANT) {
                1 => Quantization::Q8,
                _ => Quantization::Q4KM,
            };
            next.hotkey_mode = match combo_index(st.hwnd, id::HOTKEY_MODE) {
                1 => HotkeyMode::Toggle,
                _ => HotkeyMode::Hold,
            };
            if let Some(v) = number(st.hwnd, id::GPU_LAYERS) {
                next.gpu_layers = v.min(99) as u32;
            }
            if let Some(v) = number(st.hwnd, id::IDLE_UNLOAD) {
                next.idle_unload_minutes = v.min(600) as u32;
            }
            next.auto_show = checked(st.hwnd, id::AUTO_SHOW);
            next.history_enabled = checked(st.hwnd, id::HISTORY);
            next.launch_at_login = checked(st.hwnd, id::LAUNCH);
            next.app_blocklist = text(st.hwnd, id::BLOCKLIST)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
        }
        (st.on_change)(next);
    });
}

unsafe fn item(parent: HWND, id: usize) -> HWND {
    GetDlgItem(Some(parent), id as i32).unwrap_or_default()
}

unsafe fn combo_index(parent: HWND, id: usize) -> usize {
    let h = item(parent, id);
    SendMessageW(h, CB_GETCURSEL, None, None).0.max(0) as usize
}

unsafe fn checked(parent: HWND, id: usize) -> bool {
    SendMessageW(item(parent, id), BM_GETCHECK, None, None).0 == 1
}

unsafe fn text(parent: HWND, id: usize) -> String {
    let h = item(parent, id);
    let len = SendMessageW(h, WM_GETTEXTLENGTH, None, None).0 as usize;
    if len == 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len + 1];
    let copied = GetWindowTextW(h, &mut buf) as usize;
    String::from_utf16_lossy(&buf[..copied])
}

unsafe fn number(parent: HWND, id: usize) -> Option<u64> {
    text(parent, id).trim().parse().ok()
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Dark backgrounds for every child control.
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
            let dc = HDC(wp.0 as *mut core::ffi::c_void);
            // Hints are dimmer than labels; their ids are offset by 9000 at creation.
            let ctl = HWND(lp.0 as *mut core::ffi::c_void);
            let id = GetWindowLongPtrW(ctl, GWL_ID) as usize;
            SetTextColor(dc, if id >= 9000 { MUTED } else { FG });
            SetBkColor(dc, if msg == WM_CTLCOLOREDIT { CONTROL_BG } else { BG });
            SetBkMode(dc, TRANSPARENT);
            return LRESULT(dark_brush().0 as isize);
        }

        WM_COMMAND => {
            let code = ((wp.0 >> 16) & 0xffff) as u32;
            // Every change saves immediately: this is a preferences panel, not a form, and a
            // toggle that silently reverts is worse than no toggle.
            if code == CBN_SELCHANGE || code == BN_CLICKED || code == EN_KILLFOCUS {
                collect_and_save();
            }
            return LRESULT(0);
        }

        WM_CLOSE => {
            collect_and_save();
            let _ = ShowWindow(hwnd, SW_HIDE);
            return LRESULT(0);
        }

        WM_DESTROY => {
            SETTINGS_WINDOW.with(|s| *s.borrow_mut() = None);
            return LRESULT(0);
        }

        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// ---------------------------------------------------------------------------------------------
// Help
// ---------------------------------------------------------------------------------------------

/// Static text, drawn rather than built from controls — it is one block of prose and a scrollable
/// static control would need the same painting work anyway.
const HELP_TEXT: &str = "\
إزاي تكتب بصوتك

•  امسك Left Ctrl + Left Win، اتكلم، سيبهم. بيشتغل في أي مكان حتى لو الدايرة مظهرتش.
•  أو دوس على أي خانة كتابة — هتظهر دايرة صغيرة جنبها، دوس عليها.

تعرف إنه بيسجل إزاي

•  الدايرة بتبقى حمرا بمربع إيقاف وحلقة بتتوسّع.
•  الهالة حواليها بتكبر وتصغر مع صوتك — لو واقفة يبقى المايك مش سامعك.
•  بعد ما يكتب بتديك علامة صح لثانية، وبعدين ترجع مايك يعني جاهزة تاني.
•  أيقونة الـ tray بتتغيّر كمان — دي اللي بتشوفها دايماً حتى لو الدايرة مخفية.

تحريك الدايرة

امسكها واسحبها لأي مكان. أول ما تسحبها هتفضل مكانها ومش هتتنطّط ورا خانات الكتابة.
لو عايزها ترجع تتحرّك لوحدها، اختار «رجّع المكان التلقائي» من قايمة الـ tray.

حاجات مقصودة

•  مفيش علامات ترقيم — ده النص الخام من الموديل من غير أي تعديل.
•  مش بيكتب في الترمنال لوحده: اللزق في الشِل معناه تنفيذ اللي اتلزق.
•  مش بيكتب في نوافذ الأدمن — ويندوز بيمنع ده على أي برنامج عادي.
•  ٢٨ ثانية لكل تسجيل، لأن مساحة الموديل ٣٠ ثانية.
•  لو بدّلت النافذة وهو بيفرّغ، مش هيكتب في المكان الجديد — هينسخ النص للحافظة
   عشان كلامك مايروحش في شات غلط.

كل حاجة محلية

الصوت مابيخرجش من الجهاز خالص. الموديل بيشتغل على كارت الشاشة عندك، ومفيش أي
API keys ولا اشتراكات. السجل مقفول افتراضياً، والنصوص اللي بتمليها مابتتكتبش في
اللوج ولا بتدخل سجل الحافظة بتاع ويندوز.";

pub fn open_help() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(help_proc),
            hInstance: instance.into(),
            lpszClassName: HELP_CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: dark_brush(),
            ..Default::default()
        };
        RegisterClassExW(&class);

        let title = wide("نُطق — مساعدة");
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            HELP_CLASS,
            title.as_pcwstr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            600,
            640,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .context("creating the help window")?;
        set_dark_titlebar(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

unsafe extern "system" fn help_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);

            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            FillRect(dc, &client, dark_brush());

            let font: HFONT = HFONT(GetStockObject(DEFAULT_GUI_FONT).0);
            let old: HGDIOBJ = SelectObject(dc, font.into());
            SetTextColor(dc, FG);
            SetBkMode(dc, TRANSPARENT);

            let mut text: Vec<u16> = HELP_TEXT.encode_utf16().collect();
            let mut area = RECT {
                left: client.left + 20,
                top: client.top + 16,
                right: client.right - 20,
                bottom: client.bottom - 16,
            };
            // RTL reading order, so the bullets and punctuation land on the correct side.
            DrawTextW(
                dc,
                &mut text,
                &mut area,
                DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_RTLREADING,
            );

            SelectObject(dc, old);
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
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
    fn every_row_has_a_distinct_control_id() {
        let mut ids: Vec<usize> = ROWS.iter().map(|r| r.id).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "duplicate ids would read the wrong control");
    }

    #[test]
    fn hint_ids_cannot_collide_with_control_ids() {
        // Hints are created at 9000 + id so WM_CTLCOLORSTATIC can dim them; that offset must
        // stay clear of the real controls.
        assert!(ROWS.iter().all(|r| r.id < 9000));
    }

    #[test]
    fn every_combo_row_is_handled_when_reading_the_controls() {
        // A combo whose id is not in collect_and_save would silently never save.
        let handled = [id::LANGUAGE, id::QUANT, id::HOTKEY_MODE];
        for row in ROWS {
            if matches!(row.kind, Kind::Combo(_)) {
                assert!(handled.contains(&row.id), "combo {} is never read back", row.id);
            }
        }
    }

    #[test]
    fn combo_options_match_the_enums_they_set() {
        for row in ROWS {
            if let Kind::Combo(items) = row.kind {
                let expected = match row.id {
                    id::LANGUAGE => 3,   // Auto, Arabic, English
                    id::QUANT => 2,      // Q4KM, Q8
                    id::HOTKEY_MODE => 2, // Hold, Toggle
                    _ => items.len(),
                };
                assert_eq!(items.len(), expected, "row {} has the wrong option count", row.id);
            }
        }
    }

    #[test]
    fn the_help_text_covers_the_things_people_ask_about() {
        for topic in ["Left Ctrl", "الحافظة", "٢٨ ثانية", "الترمنال"] {
            assert!(HELP_TEXT.contains(topic), "help never mentions {topic}");
        }
    }
}
