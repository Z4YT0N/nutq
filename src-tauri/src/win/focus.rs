//! Detecting that the user clicked into a text box, anywhere in Windows.
//!
//! Two layers, deliberately separated:
//!
//! * A `SetWinEventHook` for `EVENT_OBJECT_FOCUS` — a cheap, global, out-of-context signal that
//!   needs no DLL injection. Its callback does nothing but forward an HWND.
//! * A dedicated MTA thread that asks UI Automation what that element actually is. UIA calls
//!   cross into the target process and a wedged provider can block indefinitely, so they never
//!   run on the hook callback (Windows silently removes slow hooks) and never on the UI thread.
//!
//! Classification is **fail-closed**. The obvious predicate — "exposes a TextPattern" — also
//! matches PDF viewers, rendered web pages, and terminal scrollback, none of which accept typed
//! input. Guessing wrong means a microphone button popping up over the user's reading, or worse,
//! text typed somewhere it does not belong. So the pill appears only for controls we positively
//! recognise; everything else still works via the hotkey.

use crate::session::AdapterKind;

/// UIA control type ids we care about.
mod control_type {
    pub const EDIT: i32 = 50004;
    pub const DOCUMENT: i32 = 50030;
    pub const COMBO_BOX: i32 = 50003;
}

/// The facts we read about a focused element, in one batched UIA request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementFacts {
    pub control_type: i32,
    pub class_name: String,
    pub framework_id: String,
    /// Lowercased executable name, e.g. `chrome.exe`.
    pub process_name: String,
    pub is_password: bool,
    pub is_enabled: bool,
    pub is_keyboard_focusable: bool,
    pub is_read_only: bool,
    pub has_text_pattern: bool,
    pub has_value_pattern: bool,
}

impl Default for ElementFacts {
    fn default() -> Self {
        Self {
            control_type: 0,
            class_name: String::new(),
            framework_id: String::new(),
            process_name: String::new(),
            is_password: false,
            is_enabled: true,
            is_keyboard_focusable: true,
            is_read_only: false,
            has_text_pattern: false,
            has_value_pattern: false,
        }
    }
}

/// Decide which adapter, if any, this element belongs to.
///
/// Returns [`AdapterKind::Unknown`] for anything unrecognised, which the session machine treats
/// as "hotkey only, never auto-show".
pub fn classify(facts: &ElementFacts) -> AdapterKind {
    // Hard disqualifiers first. A password field must never raise the pill, and a disabled or
    // unfocusable element cannot receive typing at all.
    if facts.is_password || !facts.is_enabled || !facts.is_keyboard_focusable {
        return AdapterKind::Unknown;
    }
    // Read-only is how a rendered document, a log view, or a disabled field presents itself.
    if facts.is_read_only {
        return AdapterKind::Unknown;
    }

    let class = facts.class_name.as_str();
    let process = facts.process_name.as_str();

    // Terminals before the Chromium check: Windows Terminal is XAML, but VS Code's integrated
    // terminal lives inside the same Chromium surface as its editor.
    if is_terminal(class, process) {
        return AdapterKind::Terminal;
    }

    if process == "winword.exe" || class == "_WwG" {
        return AdapterKind::Word;
    }

    // Chromium exposes every editable surface — <input>, <textarea>, contenteditable — through
    // one HWND class, so the distinction that matters is which app is hosting it.
    if class.starts_with("Chrome_RenderWidgetHostHWND") || facts.framework_id == "Chrome" {
        return if is_electron_editor(process) {
            AdapterKind::Monaco
        } else if editable_by_pattern(facts) {
            AdapterKind::Chromium
        } else {
            // A rendered page with a text pattern but nothing editable focused.
            AdapterKind::Unknown
        };
    }

    // Classic Win32 edit controls. RichEdit ships under several versioned class names.
    let is_win32_edit = matches!(class, "Edit" | "RichEdit" | "RichEdit20A" | "RichEdit20W")
        || class.starts_with("RICHEDIT")
        || class.starts_with("RichEdit50");
    if is_win32_edit && facts.control_type == control_type::EDIT {
        return AdapterKind::Win32Edit;
    }

    // WinForms/WPF/XAML text boxes report as Edit with a value pattern but arbitrary class names.
    if facts.control_type == control_type::EDIT
        && facts.has_value_pattern
        && matches!(facts.framework_id.as_str(), "WinForm" | "WPF" | "XAML" | "DirectUI")
    {
        return AdapterKind::Win32Edit;
    }

    // An editable combo box behaves like an edit control for our purposes.
    if facts.control_type == control_type::COMBO_BOX && facts.has_value_pattern && !facts.is_read_only
    {
        return AdapterKind::Win32Edit;
    }

    AdapterKind::Unknown
}

/// Whether the element claims to be editable through either UIA pattern.
///
/// Necessary but nowhere near sufficient — hence its use only *inside* an already-recognised
/// framework branch.
fn editable_by_pattern(facts: &ElementFacts) -> bool {
    matches!(
        facts.control_type,
        control_type::EDIT | control_type::DOCUMENT | control_type::COMBO_BOX
    ) && (facts.has_value_pattern || facts.has_text_pattern)
}

fn is_terminal(class: &str, process: &str) -> bool {
    matches!(
        process,
        "windowsterminal.exe" | "openconsole.exe" | "conhost.exe" | "cmd.exe" | "powershell.exe"
            | "pwsh.exe" | "wt.exe" | "alacritty.exe" | "wezterm-gui.exe"
    ) || class == "CASCADIA_HOSTING_WINDOW_CLASS"
        || class == "ConsoleWindowClass"
}

/// Electron apps whose editing surface is a code editor rather than a plain web input.
fn is_electron_editor(process: &str) -> bool {
    matches!(process, "code.exe" | "code - insiders.exe" | "cursor.exe" | "windsurf.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(control_type: i32, class: &str, framework: &str, process: &str) -> ElementFacts {
        ElementFacts {
            control_type,
            class_name: class.into(),
            framework_id: framework.into(),
            process_name: process.into(),
            has_value_pattern: true,
            ..Default::default()
        }
    }

    #[test]
    fn notepad_is_a_win32_edit() {
        let f = facts(control_type::EDIT, "Edit", "Win32", "notepad.exe");
        assert_eq!(classify(&f), AdapterKind::Win32Edit);
    }

    #[test]
    fn richedit_variants_are_recognised() {
        for class in ["RichEdit20W", "RICHEDIT50W", "RichEdit50W"] {
            let f = facts(control_type::EDIT, class, "Win32", "wordpad.exe");
            assert_eq!(classify(&f), AdapterKind::Win32Edit, "{class}");
        }
    }

    #[test]
    fn a_chrome_input_is_chromium() {
        let f = facts(
            control_type::EDIT,
            "Chrome_RenderWidgetHostHWND",
            "Chrome",
            "chrome.exe",
        );
        assert_eq!(classify(&f), AdapterKind::Chromium);
    }

    #[test]
    fn a_gmail_contenteditable_reports_as_a_document_and_still_qualifies() {
        let mut f = facts(
            control_type::DOCUMENT,
            "Chrome_RenderWidgetHostHWND",
            "Chrome",
            "chrome.exe",
        );
        f.has_text_pattern = true;
        assert_eq!(classify(&f), AdapterKind::Chromium);
    }

    #[test]
    fn vs_code_is_monaco_not_generic_chromium() {
        // Same HWND class as Chrome; only the host process distinguishes them, and Monaco needs
        // its own injection strategy.
        let f = facts(
            control_type::EDIT,
            "Chrome_RenderWidgetHostHWND",
            "Chrome",
            "code.exe",
        );
        assert_eq!(classify(&f), AdapterKind::Monaco);
    }

    #[test]
    fn word_is_its_own_adapter() {
        let f = facts(control_type::DOCUMENT, "_WwG", "Win32", "winword.exe");
        assert_eq!(classify(&f), AdapterKind::Word);
    }

    #[test]
    fn windows_terminal_never_becomes_a_generic_edit() {
        let f = facts(
            control_type::EDIT,
            "CASCADIA_HOSTING_WINDOW_CLASS",
            "XAML",
            "windowsterminal.exe",
        );
        assert_eq!(classify(&f), AdapterKind::Terminal);
        assert!(!AdapterKind::Terminal.allows_auto_show());
    }

    #[test]
    fn the_vs_code_integrated_terminal_is_a_terminal_not_monaco() {
        // Chromium surface, but the hosting process check must not win over the terminal check.
        let f = facts(
            control_type::EDIT,
            "ConsoleWindowClass",
            "Chrome",
            "code.exe",
        );
        assert_eq!(classify(&f), AdapterKind::Terminal);
    }

    #[test]
    fn a_password_field_is_never_classified_as_editable() {
        let mut f = facts(control_type::EDIT, "Edit", "Win32", "chrome.exe");
        f.is_password = true;
        assert_eq!(classify(&f), AdapterKind::Unknown);
        assert!(!AdapterKind::Unknown.allows_auto_show());
    }

    #[test]
    fn a_read_only_field_is_not_editable() {
        let mut f = facts(control_type::EDIT, "Edit", "Win32", "notepad.exe");
        f.is_read_only = true;
        assert_eq!(classify(&f), AdapterKind::Unknown);
    }

    #[test]
    fn a_disabled_field_is_not_editable() {
        let mut f = facts(control_type::EDIT, "Edit", "Win32", "notepad.exe");
        f.is_enabled = false;
        assert_eq!(classify(&f), AdapterKind::Unknown);
    }

    #[test]
    fn an_unfocusable_element_is_not_editable() {
        let mut f = facts(control_type::EDIT, "Edit", "Win32", "notepad.exe");
        f.is_keyboard_focusable = false;
        assert_eq!(classify(&f), AdapterKind::Unknown);
    }

    #[test]
    fn a_pdf_viewer_with_a_text_pattern_does_not_qualify() {
        // The exact false positive the permissive "has TextPattern" rule would produce.
        let mut f = facts(control_type::DOCUMENT, "AcrobatSDIWindow", "Win32", "acrord32.exe");
        f.has_text_pattern = true;
        f.has_value_pattern = false;
        assert_eq!(classify(&f), AdapterKind::Unknown);
    }

    #[test]
    fn a_rendered_web_page_with_nothing_editable_focused_does_not_qualify() {
        let mut f = facts(
            50033, // Pane
            "Chrome_RenderWidgetHostHWND",
            "Chrome",
            "chrome.exe",
        );
        f.has_text_pattern = true;
        f.has_value_pattern = false;
        assert_eq!(classify(&f), AdapterKind::Unknown);
    }

    #[test]
    fn a_wpf_textbox_qualifies_through_its_framework_id() {
        let f = facts(control_type::EDIT, "TextBox", "WPF", "someapp.exe");
        assert_eq!(classify(&f), AdapterKind::Win32Edit);
    }

    #[test]
    fn an_editable_combo_box_qualifies() {
        let f = facts(control_type::COMBO_BOX, "ComboBox", "Win32", "someapp.exe");
        assert_eq!(classify(&f), AdapterKind::Win32Edit);
    }

    #[test]
    fn an_unrecognised_control_falls_back_to_hotkey_only() {
        let f = facts(50025, "SomeGameCanvas", "Win32", "game.exe");
        assert_eq!(classify(&f), AdapterKind::Unknown);
    }
}
