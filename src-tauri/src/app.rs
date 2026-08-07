//! The orchestrator.
//!
//! Everything that can start, stop, or complete a recording — the focus watcher, the keyboard
//! hook, the audio thread, the engine worker, the pill's own buttons — funnels into **one
//! channel** consumed by **one brain thread** that owns the [`SessionMachine`]. Nothing else
//! holds recording state, so there is no lock ordering to get wrong and no window in which two
//! inputs can both believe they started the recording.
//!
//! The machine returns [`Effect`]s; this module is what carries them out.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::audio::capture::{Event as AudioEvent, Recorder};
use crate::audio::pcm_to_wav;
use crate::engine::audar::AudarEngine;
use crate::engine::whisper::WhisperEngine;
use crate::engine::{Decision, FailureKind, FallbackPolicy, Lang, SttEngine};
use crate::session::{
    AbortReason, AdapterKind, Effect, InitiationMode, Intent, SessionId, SessionMachine,
    MAX_RECORDING,
};
use crate::settings::{Paths, Settings};
use crate::win::inject::{choose_strategy, Strategy};
use crate::win::overlay;
use crate::win::watcher::{FocusEvent, ScreenRect};

/// What the pill renders. Mirrors the `PillState` union in the frontend.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PillState {
    Idle,
    Recording { levels: Vec<f32> },
    Transcribing,
    Inserted,
    Error { message: String },
    /// The target window changed during transcription, so the text went to the clipboard rather
    /// than into whatever the user switched to.
    Copied,
}

/// How many level samples the meter shows, and how often it is refreshed.
const METER_BARS: usize = 14;
const METER_INTERVAL: Duration = Duration::from_millis(50);

/// How long a confirmation glyph stays before the microphone returns.
///
/// Without this the tick sits there indefinitely and there is nothing to say the tool is ready
/// for the next sentence.
const CONFIRMATION_HOLD: Duration = Duration::from_millis(1000);

impl PillState {
    /// Just the variant name. Used for logging, so neither the level array nor — more
    /// importantly — the transcript ever reaches a log file.
    fn name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Recording { .. } => "recording",
            Self::Transcribing => "transcribing",
            Self::Inserted => "inserted",
            Self::Error { .. } => "error",
            Self::Copied => "copied",
        }
    }
}

/// Work handed to the engine thread, which is the only place blocking inference happens.
enum Job {
    Transcribe {
        session: SessionId,
        wav: Vec<u8>,
        lang: Lang,
    },
}

pub struct App {
    intents: Sender<Intent>,
    settings: Arc<RwLock<Settings>>,
    /// Set once the user drags the circle somewhere. From then on it stays put: having
    /// deliberately placed it, having it jump to the next text field would undo the gesture.
    pinned: Arc<AtomicBool>,
    /// Where the recording target's rect was, so the pill can be placed without re-querying UIA.
    handle: AppHandle,
}

impl App {
    /// Queue an intent from anywhere. Never blocks on the brain thread.
    pub fn send(&self, intent: Intent) {
        let _ = self.intents.send(intent);
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().expect("settings lock poisoned").clone()
    }

    pub fn update_settings(&self, next: Settings) -> Result<()> {
        next.save()?;
        *self.settings.write().expect("settings lock poisoned") = next;
        Ok(())
    }

    pub fn handle(&self) -> &AppHandle {
        &self.handle
    }

    /// Called when the webview begins a drag.
    pub fn pin(&self) {
        self.pinned.store(true, Ordering::Relaxed);
    }

    /// Hand automatic placement back.
    pub fn unpin(&self) {
        self.pinned.store(false, Ordering::Relaxed);
    }
}

/// Start every background thread and return the handle the Tauri commands talk to.
pub fn start(handle: AppHandle) -> Result<App> {
    let settings = Arc::new(RwLock::new(Settings::load()));
    let exe_dir = std::env::current_exe()?
        .parent()
        .context("executable has no parent directory")?
        .to_path_buf();
    let paths = Paths::discover(&exe_dir);
    tracing::info!("resources at {}", paths.root.display());

    let (intent_tx, intent_rx) = mpsc::channel::<Intent>();
    let pinned = Arc::new(AtomicBool::new(false));

    // --- audio ---------------------------------------------------------------------------
    // Moved wholesale into the brain thread, which both commands it and drains its events.
    let recorder = Recorder::spawn().context("starting audio capture")?;

    // The anchor rectangle travels beside the focus intent rather than inside it: the session
    // machine has no business knowing about screen coordinates.
    let anchor: Arc<RwLock<Option<ScreenRect>>> = Arc::new(RwLock::new(None));

    // --- focus watcher -------------------------------------------------------------------
    {
        let intents = intent_tx.clone();
        let settings = Arc::clone(&settings);
        let anchor = Arc::clone(&anchor);
        let watcher = crate::win::watcher::FocusWatcher::spawn(move |event| {
            if let FocusEvent::Editable { rect, .. } = &event {
                if let Ok(mut slot) = anchor.write() {
                    *slot = Some(*rect);
                }
            }
            let cfg = settings.read().map(|s| s.clone()).unwrap_or_default();
            let _ = intents.send(focus_intent(event, &cfg));
        });
        match watcher {
            // Leaked deliberately: the watcher lives for the whole process, and dropping it
            // would unhook focus detection.
            Ok(w) => std::mem::forget(w),
            Err(e) => tracing::error!("focus detection unavailable: {e:#}"),
        }
    }

    // --- hotkey --------------------------------------------------------------------------
    {
        let (edge_tx, edge_rx) = mpsc::channel();
        let chord = crate::win::hotkey::Chord::new(
            settings.read().map(|s| s.hotkey_chord.clone()).unwrap_or_default(),
        );
        tracing::info!(chord = %chord.describe(), keys = ?chord.keys().collect::<Vec<_>>(), "hold-to-talk chord");
        match crate::win::hotkey::KeyboardHook::install(chord, edge_tx) {
            Ok(hook) => {
                std::mem::forget(hook);
                let intents = intent_tx.clone();
                let settings = Arc::clone(&settings);
                std::thread::Builder::new()
                    .name("nutq-hotkey-pump".into())
                    .spawn(move || {
                        while let Ok(edge) = edge_rx.recv() {
                            tracing::info!(?edge, "hotkey edge");
                            let mode = settings
                                .read()
                                .map(|s| s.hotkey_mode)
                                .unwrap_or(crate::settings::HotkeyMode::Hold);
                            if let Some(intent) = hotkey_intent(edge, mode) {
                                let _ = intents.send(intent);
                            }
                        }
                    })
                    .context("spawning the hotkey pump")?;
            }
            Err(e) => tracing::error!("hotkey unavailable: {e:#}"),
        }
    }

    // --- engines -------------------------------------------------------------------------
    let (job_tx, job_rx) = mpsc::channel::<Job>();
    {
        let settings = Arc::clone(&settings);
        let paths = paths.clone();
        let intents = intent_tx.clone();
        std::thread::Builder::new()
            .name("nutq-engine".into())
            .spawn(move || engine_thread(job_rx, intents, settings, paths))
            .context("spawning the engine worker")?;
    }

    // --- the brain -----------------------------------------------------------------------
    {
        let settings = Arc::clone(&settings);
        let handle = handle.clone();
        let intents = intent_tx.clone();
        let pinned = Arc::clone(&pinned);
        std::thread::Builder::new()
            .name("nutq-brain".into())
            .spawn(move || {
                brain_thread(intent_rx, intents, handle, settings, recorder, job_tx, anchor, pinned)
            })
            .context("spawning the orchestrator")?;
    }

    Ok(App {
        intents: intent_tx,
        settings,
        pinned,
        handle,
    })
}

/// Owns the session machine and applies its effects. Single-threaded by construction.
#[allow(clippy::too_many_arguments)]
fn brain_thread(
    intents: mpsc::Receiver<Intent>,
    self_tx: Sender<Intent>,
    handle: AppHandle,
    settings: Arc<RwLock<Settings>>,
    recorder: Recorder,
    jobs: Sender<Job>,
    anchor: Arc<RwLock<Option<ScreenRect>>>,
    pinned: Arc<AtomicBool>,
) {
    let auto_show = settings.read().map(|s| s.auto_show).unwrap_or(true);
    let mut machine = SessionMachine::new(auto_show);
    let mut levels: Vec<f32> = Vec::new();
    let mut last_meter = Instant::now();
    let mut revert_at: Option<Instant> = None;
    let mut deadline: Option<(SessionId, Instant)> = None;

    loop {
        // Pump both channels plus the duration watchdog on one loop, so nothing needs a lock.
        let intent = match intents.recv_timeout(Duration::from_millis(50)) {
            Ok(i) => Some(i),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };

        while let Ok(event) = recorder.events.try_recv() {
            match event {
                AudioEvent::Level(l) => {
                    levels.push(l);
                    if levels.len() > METER_BARS {
                        levels.drain(..levels.len() - METER_BARS);
                    }
                    // ~20 Hz is smooth to the eye; the raw rate is a thousand times that.
                    if last_meter.elapsed() >= METER_INTERVAL {
                        last_meter = Instant::now();
                        emit(&handle, PillState::Recording { levels: levels.clone() });
                    }
                }
                AudioEvent::Captured { pcm, had_speech } => {
                    tracing::info!(
                        samples = pcm.len(),
                        seconds = pcm.len() as f32 / crate::audio::SAMPLE_RATE as f32,
                        had_speech,
                        "capture finished"
                    );
                    if let Some(session) = machine.current_session() {
                        let samples = if had_speech { pcm.len() } else { 0 };
                        if had_speech {
                            match pcm_to_wav(&pcm) {
                                Ok(wav) => {
                                    let lang =
                                        settings.read().map(|s| s.language).unwrap_or_default();
                                    let _ = jobs.send(Job::Transcribe { session, wav, lang });
                                }
                                Err(e) => {
                                    let _ = self_tx.send(Intent::TranscriptFailed {
                                        session,
                                        error: e.to_string(),
                                    });
                                }
                            }
                        }
                        let _ = self_tx.send(Intent::CaptureFinished { session, samples });
                    }
                }
                AudioEvent::MaxDurationReached => {
                    tracing::warn!("audio worker hit the sample cap");
                    if let Some(session) = machine.current_session() {
                        let _ = self_tx.send(Intent::MaxDurationReached { session });
                    }
                }
                AudioEvent::Error(e) => {
                    tracing::error!("audio: {e}");
                    emit(&handle, PillState::Error { message: e });
                }
            }
        }

        if let Some(at) = revert_at {
            if Instant::now() >= at {
                revert_at = None;
                tracing::info!("confirmation held; back to idle");
                emit(&handle, PillState::Idle);
            }
        }

        // Watchdog: a lost key-up (lock screen, UAC, hook removal) must not record forever.
        if let Some((session, at)) = deadline {
            if Instant::now() >= at {
                deadline = None;
                let _ = self_tx.send(Intent::MaxDurationReached { session });
            }
        }

        let Some(intent) = intent else { continue };

        let before = machine.state();
        let effect = machine.handle(intent);
        if !matches!(effect, Effect::None) {
            tracing::info!(?before, after = ?machine.state(), effect = effect_name(&effect), "transition");
        }
        match effect {
            Effect::None => {}
            Effect::ShowPill => {
                if pinned.load(Ordering::Relaxed) {
                    show_pill_in_place(&handle);
                } else {
                    match anchor.read().ok().and_then(|a| *a) {
                        Some(rect) => show_pill(&handle, rect),
                        None => show_pill_in_place(&handle),
                    }
                }
                emit(&handle, PillState::Idle);
                let _ = recorder.arm();
            }
            Effect::HidePill => {
                tracing::info!("hiding pill");
                hide_pill(&handle);
                let _ = recorder.disarm();
            }
            Effect::StartCapture(session) => {
                levels.clear();
                last_meter = Instant::now();
                revert_at = None;
                deadline = Some((session, Instant::now() + MAX_RECORDING));
                // The pill may well be hidden — hold-to-talk works with no text field focused
                // at all — and a recording nobody can see is worse than no recording. Show it
                // wherever we can, falling back to where Windows puts its own dictation bar.
                if pinned.load(Ordering::Relaxed) {
                    show_pill_in_place(&handle);
                } else {
                    let rect = anchor
                        .read()
                        .ok()
                        .and_then(|a| *a)
                        .unwrap_or_else(|| fallback_anchor(&handle));
                    show_pill(&handle, rect);
                }
                let _ = recorder.arm();
                let _ = recorder.start();
                emit(&handle, PillState::Recording { levels: Vec::new() });
            }
            Effect::StopCapture(_) => {
                deadline = None;
                let _ = recorder.stop();
            }
            Effect::Transcribe(_) => emit(&handle, PillState::Transcribing),
            Effect::ValidateTarget(session) => {
                // The machine's frozen target, never the brain's running one: `target` tracks
                // whatever has focus *now*, which is exactly what must not receive the text.
                let still_valid = machine
                    .recording_target()
                    .is_some_and(crate::win::watcher::is_still_focused);
                let _ = self_tx.send(Intent::TargetValidated {
                    session,
                    still_valid,
                });
            }
            Effect::Insert { session, text } => {
                let frozen = machine.recording_target().cloned();
                let adapter = frozen.as_ref().map_or(AdapterKind::Unknown, |t| t.adapter);
                let override_for_app = frozen.as_ref().and_then(|t| {
                    settings.read().ok()?.injection_override(&t.class_name)
                });
                match deliver(&handle, &text, adapter, override_for_app) {
                    Ok(true) => {
                        emit(&handle, PillState::Inserted);
                        revert_at = Some(Instant::now() + CONFIRMATION_HOLD);
                        let _ = self_tx.send(Intent::InsertFinished { session });
                    }
                    Ok(false) | Err(_) => {
                        // Could not type it; the words must not simply vanish.
                        rescue_to_clipboard(&handle, &text);
                        revert_at = Some(Instant::now() + CONFIRMATION_HOLD);
                        let _ = self_tx.send(Intent::InsertFinished { session });
                    }
                }
            }
            Effect::OfferManualPaste { text, .. } => {
                rescue_to_clipboard(&handle, &text);
                // Longer: this one is telling the user something they may need to act on.
                revert_at = Some(Instant::now() + CONFIRMATION_HOLD * 3);
            }
            Effect::Abort { reason, .. } => {
                deadline = None;
                let _ = recorder.stop();
                emit(&handle, abort_state(&reason));
            }
        }
    }
}

/// Effect variant name only — `Insert` and `OfferManualPaste` carry the user's dictation.
fn effect_name(effect: &Effect) -> &'static str {
    match effect {
        Effect::None => "none",
        Effect::ShowPill => "showPill",
        Effect::HidePill => "hidePill",
        Effect::StartCapture(_) => "startCapture",
        Effect::StopCapture(_) => "stopCapture",
        Effect::Transcribe(_) => "transcribe",
        Effect::ValidateTarget(_) => "validateTarget",
        Effect::Insert { .. } => "insert",
        Effect::OfferManualPaste { .. } => "offerManualPaste",
        Effect::Abort { .. } => "abort",
    }
}

fn abort_state(reason: &AbortReason) -> PillState {
    match reason {
        // Silence is the common case — the user tapped by mistake. Not worth an error banner.
        AbortReason::NoSpeechDetected | AbortReason::UserCancelled => PillState::Idle,
        AbortReason::MaxDurationReached => PillState::Error {
            message: "التسجيل طويل أوي".into(),
        },
        AbortReason::EngineFailed(e) => PillState::Error { message: e.clone() },
        AbortReason::TargetLost => PillState::Idle,
    }
}

/// Deliver text using the ladder. Returns whether it actually landed.
fn deliver(
    handle: &AppHandle,
    text: &str,
    adapter: AdapterKind,
    override_for_app: Option<Strategy>,
) -> Result<bool> {
    match choose_strategy(adapter, text, override_for_app) {
        Strategy::Unicode => {
            crate::win::inject::type_unicode(text)?;
            Ok(true)
        }
        Strategy::ClipboardPaste => {
            let hwnd = pill_hwnd(handle).unwrap_or(0);
            crate::win::inject::paste_via_clipboard(text, hwnd)?;
            Ok(true)
        }
        // Terminals and unrecognised controls are never typed into automatically.
        Strategy::Manual => Ok(false),
    }
}

/// Last resort when the transcript cannot be typed: put it on the clipboard.
///
/// The pill is a single circle with nowhere to show text, and the alternative is throwing away
/// something the user just said. Overwriting the clipboard is the lesser harm — and it is what
/// the user would do by hand anyway. The privacy exclusion formats still apply, so it does not
/// land in clipboard history.
fn rescue_to_clipboard(handle: &AppHandle, text: &str) {
    #[cfg(windows)]
    {
        let hwnd = handle
            .get_webview_window("pill")
            .and_then(|w| w.hwnd().ok())
            .map(|h| h.0 as isize)
            .unwrap_or(0);
        if let Err(e) = crate::win::inject::copy_to_clipboard(text, hwnd) {
            tracing::error!("could not rescue the transcript to the clipboard: {e:#}");
            emit(handle, PillState::Error { message: "النص ضاع".into() });
            return;
        }
    }
    emit(handle, PillState::Copied);
}

fn emit(handle: &AppHandle, state: PillState) {
    tracing::debug!(state = state.name(), "pill state");
    set_tray_state(handle, &state);
    if let Err(e) = handle.emit("pill-state", state) {
        tracing::error!("could not emit pill state: {e}");
    }
}

/// Mirror the state onto the tray icon.
///
/// The pill can be behind a window, on another monitor, or hidden entirely; the tray is the only
/// place the user can always look to answer "is it listening right now?".
fn set_tray_state(handle: &AppHandle, state: &PillState) {
    use tauri::image::Image;

    let (bytes, tip): (&[u8], &str) = match state {
        PillState::Recording { .. } => (
            include_bytes!("../icons/tray-recording.png"),
            "نُطق — بيسمع…",
        ),
        PillState::Transcribing => (include_bytes!("../icons/tray-busy.png"), "نُطق — بيفرّغ…"),
        PillState::Copied => (
            include_bytes!("../icons/tray-idle.png"),
            "نُطق — الخانة اتغيّرت، النص في الحافظة",
        ),
        _ => (include_bytes!("../icons/tray-idle.png"), "نُطق"),
    };

    let Some(tray) = handle.tray_by_id("nutq") else { return };
    if let Ok(image) = Image::from_bytes(bytes) {
        let _ = tray.set_icon(Some(image));
    }
    let _ = tray.set_tooltip(Some(tip));
}

/// Where the pill goes when no text field is focused: bottom-centre of the primary monitor,
/// just above the taskbar — the same place Windows puts its own voice typing bar, so it is
/// where people already look.
fn fallback_anchor(handle: &AppHandle) -> ScreenRect {
    let work = overlay::monitor_work_area((0, 0));
    let half = pill_hwnd(handle).map_or(34, |h| overlay::window_size(h).0 / 2);
    let centre = (work.left + work.right) / 2;
    let y = work.bottom - 140;
    // `place` left-aligns to the anchor, so shift left by half a pill to actually centre it.
    ScreenRect {
        left: centre - half,
        top: y,
        right: centre - half,
        bottom: y,
    }
}

fn pill_hwnd(handle: &AppHandle) -> Option<isize> {
    let window = handle.get_webview_window("pill")?;
    window.hwnd().ok().map(|h| h.0 as isize)
}

fn show_pill(handle: &AppHandle, anchor: ScreenRect) {
    let Some(hwnd) = pill_hwnd(handle) else { return };
    let work = overlay::monitor_work_area((anchor.left, anchor.top));
    // Real physical size, not a constant: the configured 56 is logical, and on a 125 % display
    // the window is 70 physical pixels wide.
    let (x, y) = overlay::place(anchor, work, overlay::window_size(hwnd));
    let _ = overlay::move_to(hwnd, x, y);
    let _ = overlay::show_without_activating(hwnd);
}

/// Show it without moving it — the user put it there deliberately.
fn show_pill_in_place(handle: &AppHandle) {
    if let Some(hwnd) = pill_hwnd(handle) {
        let _ = overlay::show_without_activating(hwnd);
    }
}

fn hide_pill(handle: &AppHandle) {
    if let Some(hwnd) = pill_hwnd(handle) {
        overlay::hide(hwnd);
    }
}

/// Runs transcription. Blocking by nature, which is exactly why it is not on the brain thread.
fn engine_thread(
    jobs: mpsc::Receiver<Job>,
    intents: Sender<Intent>,
    settings: Arc<RwLock<Settings>>,
    paths: Paths,
) {
    let cfg = settings.read().map(|s| s.clone()).unwrap_or_default();
    let mut audar = AudarEngine::new(
        paths.llama_server(),
        paths.audar_model(cfg.quantization),
        paths.mmproj(),
        paths.logs(),
        cfg.gpu_layers,
    );
    let mut whisper = WhisperEngine::new(
        paths.whisper_server(),
        paths.whisper_model(),
        paths.logs(),
        cfg.whisper_threads,
    );
    let mut policy = FallbackPolicy::default();

    while let Ok(job) = jobs.recv() {
        let Job::Transcribe { session, wav, lang } = job;

        let started = Instant::now();
        let result = if policy.primary_healthy() {
            match audar.transcribe(&wav, lang) {
                Ok(text) => {
                    policy.on_primary_success();
                    Ok(text)
                }
                Err(e) => {
                    tracing::warn!("audar failed: {e:#}");
                    let kind = classify_failure(&e);
                    // Retry *this* recording rather than making the user say it again.
                    match policy.on_primary_failure(kind) {
                        Decision::RetryOnFallback => {
                            // Free the GPU before the fallback needs it.
                            let _ = audar.shutdown();
                            whisper.transcribe(&wav, lang)
                        }
                        Decision::GiveUp => Err(e),
                    }
                }
            }
        } else {
            whisper.transcribe(&wav, lang)
        };

        match result {
            Ok(text) => {
                tracing::info!("transcribed in {:?}", started.elapsed());
                let _ = intents.send(Intent::TranscriptReady { session, text });
            }
            Err(e) => {
                let _ = intents.send(Intent::TranscriptFailed {
                    session,
                    error: format!("{e:#}"),
                });
            }
        }
    }
}

fn classify_failure(error: &anyhow::Error) -> FailureKind {
    let text = format!("{error:#}").to_lowercase();
    if text.contains("exited") || text.contains("not running") || text.contains("missing") {
        FailureKind::Unavailable
    } else {
        FailureKind::Retryable
    }
}

/// Translate a focus event into the intent the machine understands.
pub fn focus_intent(event: FocusEvent, settings: &Settings) -> Intent {
    match event {
        FocusEvent::Editable { target, .. } => {
            // The blocklist is applied here rather than in the classifier, because it is a user
            // preference rather than a fact about the control.
            if settings.is_blocked(&target.class_name) {
                Intent::FocusLost
            } else {
                Intent::FocusGained(target)
            }
        }
        FocusEvent::NotEditable => Intent::FocusLost,
    }
}

/// Map a hotkey edge onto a start/stop intent for the configured mode.
pub fn hotkey_intent(edge: crate::win::hotkey::Edge, mode: crate::settings::HotkeyMode) -> Option<Intent> {
    use crate::settings::HotkeyMode;
    use crate::win::hotkey::Edge;
    match (mode, edge) {
        (HotkeyMode::Hold, Edge::Engaged) => {
            Some(Intent::StartRequested(InitiationMode::HoldHotkey))
        }
        (HotkeyMode::Hold, Edge::Released) => {
            Some(Intent::StopRequested(InitiationMode::HoldHotkey))
        }
        // In toggle mode only the press matters; the release is noise.
        (HotkeyMode::Toggle, Edge::Engaged) => {
            Some(Intent::StartRequested(InitiationMode::ToggleHotkey))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::TargetFingerprint;
    use crate::settings::HotkeyMode;
    use crate::win::hotkey::Edge;

    #[test]
    fn hold_mode_maps_both_edges() {
        assert!(matches!(
            hotkey_intent(Edge::Engaged, HotkeyMode::Hold),
            Some(Intent::StartRequested(InitiationMode::HoldHotkey))
        ));
        assert!(matches!(
            hotkey_intent(Edge::Released, HotkeyMode::Hold),
            Some(Intent::StopRequested(InitiationMode::HoldHotkey))
        ));
    }

    #[test]
    fn toggle_mode_ignores_the_release() {
        assert!(hotkey_intent(Edge::Released, HotkeyMode::Toggle).is_none());
        assert!(matches!(
            hotkey_intent(Edge::Engaged, HotkeyMode::Toggle),
            Some(Intent::StartRequested(InitiationMode::ToggleHotkey))
        ));
    }

    #[test]
    fn a_blocked_app_is_treated_as_no_editable_focus() {
        let mut settings = Settings::default();
        settings.app_blocklist.push("Edit".into());
        let target = TargetFingerprint {
            hwnd: 1,
            pid: 2,
            runtime_id: vec![],
            class_name: "Edit".into(),
            adapter: AdapterKind::Win32Edit,
        };
        let event = FocusEvent::Editable {
            target,
            rect: ScreenRect { left: 0, top: 0, right: 200, bottom: 24 },
        };
        assert!(matches!(focus_intent(event, &settings), Intent::FocusLost));
    }

    #[test]
    fn silence_and_cancellation_return_to_idle_without_an_error_banner() {
        assert!(matches!(
            abort_state(&AbortReason::NoSpeechDetected),
            PillState::Idle
        ));
        assert!(matches!(abort_state(&AbortReason::UserCancelled), PillState::Idle));
    }

    #[test]
    fn a_dead_sidecar_is_classified_as_unavailable() {
        let e = anyhow::anyhow!("audar exited with code 1 before becoming ready");
        assert_eq!(classify_failure(&e), FailureKind::Unavailable);
    }

    #[test]
    fn a_timeout_is_retryable_rather_than_fatal() {
        let e = anyhow::anyhow!("operation timed out");
        assert_eq!(classify_failure(&e), FailureKind::Retryable);
    }
}
