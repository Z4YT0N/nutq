//! Persisted configuration.
//!
//! Defaults are chosen from the Step 0 measurements rather than taste — see `SPIKE-RESULTS.md`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::engine::Lang;
use crate::win::inject::Strategy;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quantization {
    /// 1.28 GB. The default: measured faster than Q8 (575 ms vs 680 ms warm) *and* 693 MiB
    /// lighter, with no accuracy difference worth the VRAM on a card that also drives the
    /// desktop.
    Q4KM,
    /// 2.17 GB. Available for anyone who wants to spend the headroom.
    Q8,
}

impl Quantization {
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Q4KM => "Audar-ASR-V1-Turbo-Q4_K_M.gguf",
            Self::Q8 => "Audar-ASR-V1-Turbo-Q8_0.gguf",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HotkeyMode {
    /// Hold the chord, speak, release. Needs the low-level keyboard hook.
    Hold,
    /// Tap to start, tap to stop.
    Toggle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub language: Lang,
    pub quantization: Quantization,
    /// Layers offloaded to the GPU. 99 means "all"; measured at 2723 MiB for Q4, ~570 ms warm.
    /// Lowering it trades latency for VRAM (16 layers = 2166 MiB but ~2400 ms).
    pub gpu_layers: u32,
    /// Threads for the CPU-side Whisper fallback.
    pub whisper_threads: u32,

    /// Whether focusing a text field may raise the pill by itself. The hotkey works regardless.
    pub auto_show: bool,
    /// Executables that never get an automatic pill, lowercased (`teams.exe`).
    pub app_blocklist: Vec<String>,
    /// Per-app injection overrides learned from failures, keyed by lowercased executable.
    pub injection_overrides: BTreeMap<String, Strategy>,

    pub hotkey_mode: HotkeyMode,
    /// Virtual-key codes forming the push-to-talk chord.
    pub hotkey_chord: Vec<u16>,

    /// Off by default. A local transcription tool can still undermine privacy by quietly
    /// accumulating everything its owner has dictated.
    pub history_enabled: bool,
    pub history_limit: usize,

    /// Unload the model after this many idle minutes. Zero keeps it warm forever.
    pub idle_unload_minutes: u32,

    pub launch_at_login: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: Lang::Auto,
            quantization: Quantization::Q4KM,
            gpu_layers: 99,
            whisper_threads: 8,
            auto_show: true,
            app_blocklist: Vec::new(),
            injection_overrides: BTreeMap::new(),
            hotkey_mode: HotkeyMode::Hold,
            hotkey_chord: crate::win::hotkey::Chord::default_hold().keys().collect(),
            history_enabled: false,
            history_limit: 100,
            // Long enough to cover a normal work rhythm, short enough that an idle laptop gets
            // its 2.7 GB back.
            idle_unload_minutes: 10,
            launch_at_login: false,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        match Self::path().and_then(|p| Self::load_from(&p)) {
            Ok(s) => s,
            Err(e) => {
                tracing::info!("using default settings: {e:#}");
                Self::default()
            }
        }
    }

    fn load_from(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).context("parsing settings.json")
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        // Write-then-rename, so a crash mid-write cannot leave an unparseable settings file.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn path() -> Result<PathBuf> {
        Ok(Self::config_dir()?.join("settings.json"))
    }

    pub fn config_dir() -> Result<PathBuf> {
        Ok(dirs::config_dir()
            .context("no config directory on this system")?
            .join("Nutq"))
    }

    /// Whether a given executable should be denied an automatic pill.
    pub fn is_blocked(&self, process_name: &str) -> bool {
        let name = process_name.to_lowercase();
        self.app_blocklist.iter().any(|b| b.to_lowercase() == name)
    }

    pub fn injection_override(&self, process_name: &str) -> Option<Strategy> {
        self.injection_overrides
            .get(&process_name.to_lowercase())
            .copied()
    }
}

/// Where the models and sidecar binaries live.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    /// Resolve against the installed layout, falling back to the development tree so
    /// `cargo tauri dev` finds the same files without a second copy.
    pub fn discover(exe_dir: &Path) -> Self {
        for candidate in [
            exe_dir.to_path_buf(),
            exe_dir.join("resources"),
            // src-tauri/target/debug/nutq.exe -> repo root
            exe_dir.join("..").join("..").join(".."),
        ] {
            if candidate.join("models").is_dir() && candidate.join("binaries").is_dir() {
                return Self {
                    root: candidate.canonicalize().unwrap_or(candidate),
                };
            }
        }
        Self {
            root: exe_dir.to_path_buf(),
        }
    }

    pub fn models(&self) -> PathBuf {
        self.root.join("models")
    }
    pub fn llama_server(&self) -> PathBuf {
        self.root.join("binaries").join("llama").join("llama-server.exe")
    }
    pub fn whisper_server(&self) -> PathBuf {
        self.root
            .join("binaries")
            .join("whisper")
            .join("Release")
            .join("whisper-server.exe")
    }
    pub fn whisper_model(&self) -> PathBuf {
        self.models().join("ggml-large-v3-turbo-q5_0.bin")
    }
    pub fn mmproj(&self) -> PathBuf {
        self.models().join("mmproj-Audar-ASR-V1-Turbo.gguf")
    }
    pub fn audar_model(&self, q: Quantization) -> PathBuf {
        self.models().join(q.file_name())
    }
    pub fn logs(&self) -> PathBuf {
        Settings::config_dir()
            .unwrap_or_else(|_| self.root.clone())
            .join("logs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_follow_the_spike_measurements() {
        let s = Settings::default();
        assert_eq!(s.quantization, Quantization::Q4KM, "Q4 measured faster and lighter");
        assert_eq!(s.gpu_layers, 99, "partial offload cost 4x the latency");
        assert_eq!(s.language, Lang::Auto, "the Arabic prompt was measured to be inert");
    }

    #[test]
    fn history_is_off_until_asked_for() {
        assert!(!Settings::default().history_enabled);
    }

    #[test]
    fn the_default_chord_avoids_the_altgr_collision() {
        let s = Settings::default();
        let chord = crate::win::hotkey::Chord::new(s.hotkey_chord.clone());
        assert!(!chord.collides_with_altgr());
    }

    #[test]
    fn settings_round_trip_through_json() {
        let mut original = Settings::default();
        original.app_blocklist.push("Teams.exe".into());
        original
            .injection_overrides
            .insert("slack.exe".into(), Strategy::ClipboardPaste);
        let text = serde_json::to_string(&original).unwrap();
        let parsed: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.app_blocklist, original.app_blocklist);
        assert_eq!(
            parsed.injection_override("SLACK.EXE"),
            Some(Strategy::ClipboardPaste),
            "lookups must be case-insensitive"
        );
    }

    #[test]
    fn a_partial_settings_file_fills_in_defaults() {
        // Adding a field in a later version must not orphan an existing user's file.
        let parsed: Settings = serde_json::from_str(r#"{"auto_show": false}"#).unwrap();
        assert!(!parsed.auto_show);
        assert_eq!(parsed.quantization, Quantization::Q4KM);
    }

    #[test]
    fn blocklist_matching_ignores_case() {
        let mut s = Settings::default();
        s.app_blocklist.push("KeePass.exe".into());
        assert!(s.is_blocked("keepass.exe"));
        assert!(!s.is_blocked("notepad.exe"));
    }

    #[test]
    fn quantization_maps_to_the_downloaded_file_names() {
        assert_eq!(Quantization::Q4KM.file_name(), "Audar-ASR-V1-Turbo-Q4_K_M.gguf");
        assert_eq!(Quantization::Q8.file_name(), "Audar-ASR-V1-Turbo-Q8_0.gguf");
    }
}
