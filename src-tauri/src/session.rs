//! The single owner of all recording state.
//!
//! Both the pill and the hotkey can start and stop a recording, and the engine finishes
//! asynchronously. Handling those as independent event callbacks produces double starts,
//! premature stops, and — worst — transcripts inserted into windows that are no longer the
//! recording target. So every one of those inputs is an *intent* routed through this machine,
//! and nothing else is allowed to hold recording state.
//!
//! The rule that makes late results safe: every recording gets a monotonically increasing
//! [`SessionId`], and a transcript whose id is no longer current is **discarded, never inserted**.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Identifies one recording attempt. Monotonic for the process lifetime; never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(u64);

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "s{}", self.0)
    }
}

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

impl SessionId {
    fn next() -> Self {
        Self(NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// How the user started this recording. Determines how it is allowed to stop: a hold-to-talk
/// session ends on key-up, the other two end on an explicit second action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitiationMode {
    /// Clicked the mic button on the pill.
    Pill,
    /// Held the push-to-talk chord. Ends on key-up (or the watchdog).
    HoldHotkey,
    /// Tapped the toggle chord. Ends on a second tap.
    ToggleHotkey,
}

impl InitiationMode {
    /// Whether a key-up event is what ends this session. Guards against a stray key-up from a
    /// previous chord press stopping a recording the user started by clicking the pill.
    pub fn ends_on_key_up(self) -> bool {
        matches!(self, Self::HoldHotkey)
    }
}

/// Identity of the control we intend to type into, captured when recording starts.
///
/// This is deliberately a value type with no live COM pointers: UIA elements can be recycled or
/// go stale, and holding one across an async transcription is how you end up writing into a
/// different control than the user was looking at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFingerprint {
    pub hwnd: isize,
    pub pid: u32,
    /// UIA `RuntimeId` — the closest thing to a stable identity for an element.
    pub runtime_id: Vec<i32>,
    pub class_name: String,
    pub adapter: AdapterKind,
}

/// Which per-framework injection/qualification strategy applies to a target.
///
/// Auto-show is fail-closed: [`AdapterKind::Unknown`] never raises the pill on its own, because a
/// generic "exposes a text pattern" test also matches PDF viewers, rendered web pages, and
/// terminal scrollback — none of which accept typed input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterKind {
    /// Classic Win32 `Edit` / `RichEdit`.
    Win32Edit,
    /// Chromium `<input>`, `<textarea>`, or a contenteditable surface.
    Chromium,
    /// Monaco, as embedded in VS Code.
    Monaco,
    /// Microsoft Word's document surface.
    Word,
    /// A terminal. Auto-pill off by default: paste semantics are shell-specific and multiline
    /// paste can trigger confirmation prompts.
    Terminal,
    /// Anything we have not positively identified.
    Unknown,
}

impl AdapterKind {
    /// Whether focusing this kind of control may raise the pill by itself.
    pub fn allows_auto_show(self) -> bool {
        match self {
            Self::Win32Edit | Self::Chromium | Self::Monaco | Self::Word => true,
            // Both off by default — the hotkey still works in each.
            Self::Terminal | Self::Unknown => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    /// A qualifying target has focus and the pill is showing, but we are not capturing.
    Armed,
    Recording,
    /// Capture stopped; draining the tail of the audio buffer.
    Finalizing,
    Transcribing,
    /// Deciding whether the original target is still safe to type into.
    ValidatingTarget,
    Inserting,
}

/// Why a session ended without inserting text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbortReason {
    /// User pressed Escape or clicked away.
    UserCancelled,
    /// Recording hit the hard duration cap.
    MaxDurationReached,
    /// Nothing above the noise floor was captured.
    NoSpeechDetected,
    /// Every engine failed.
    EngineFailed(String),
    /// The target moved on. The transcript survives — it is offered as Copy/Paste in the pill.
    TargetLost,
}

/// What the caller should do as a result of an intent. The machine never performs side effects
/// itself; it decides, and the shell carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    None,
    ShowPill,
    HidePill,
    StartCapture(SessionId),
    StopCapture(SessionId),
    Transcribe(SessionId),
    ValidateTarget(SessionId),
    Insert {
        session: SessionId,
        text: String,
    },
    /// Target validation failed. Keep the text visible with Copy/Paste actions rather than
    /// typing it somewhere the user was not looking.
    OfferManualPaste {
        session: SessionId,
        text: String,
    },
    Abort {
        session: SessionId,
        reason: AbortReason,
    },
}

/// Inputs to the machine. Every user action and async completion is one of these.
#[derive(Debug, Clone)]
pub enum Intent {
    /// A qualifying editable control took focus.
    FocusGained(TargetFingerprint),
    /// Focus left the target, or landed somewhere that does not qualify.
    FocusLost,
    /// Mic clicked, or a hotkey went down.
    StartRequested(InitiationMode),
    /// Mic clicked again, hotkey released, or the toggle chord tapped a second time.
    StopRequested(InitiationMode),
    /// Escape, or the pill's close button.
    Cancel,
    /// Capture drained and produced this many samples.
    CaptureFinished { session: SessionId, samples: usize },
    /// An engine returned. May be stale.
    TranscriptReady { session: SessionId, text: String },
    /// Every engine failed for this session.
    TranscriptFailed { session: SessionId, error: String },
    /// Target validation completed.
    TargetValidated { session: SessionId, still_valid: bool },
    /// Insertion completed.
    InsertFinished { session: SessionId },
    /// The duration cap fired.
    MaxDurationReached { session: SessionId },
}

/// Hard cap on a single recording.
///
/// Audar's context is 30 s windows. We stop at 28 s rather than silently splitting and
/// concatenating: an energy gate clips quiet Arabic consonants and can cut mid-word, and
/// independent chunks lose the code-switching context that makes this model worth using.
/// Long-form chunking is a separate, tested feature.
pub const MAX_RECORDING: Duration = Duration::from_secs(28);

#[derive(Debug)]
struct Active {
    id: SessionId,
    mode: InitiationMode,
    target: Option<TargetFingerprint>,
    started_at: Instant,
    /// Held across transcription so a failed validation can still offer the text.
    transcript: Option<String>,
}

/// The state machine. Single-threaded by contract — wrap it in a mutex and route every intent
/// through [`SessionMachine::handle`].
#[derive(Debug)]
pub struct SessionMachine {
    state: State,
    active: Option<Active>,
    /// The currently focused qualifying target, if any. Distinct from the *recording* target,
    /// which is frozen at start.
    focused: Option<TargetFingerprint>,
    pill_visible: bool,
    auto_show: bool,
}

impl Default for SessionMachine {
    fn default() -> Self {
        Self::new(true)
    }
}

impl SessionMachine {
    pub fn new(auto_show: bool) -> Self {
        Self {
            state: State::Idle,
            active: None,
            focused: None,
            pill_visible: false,
            auto_show,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn current_session(&self) -> Option<SessionId> {
        self.active.as_ref().map(|a| a.id)
    }

    /// The target frozen when recording started — **not** whatever has focus now.
    ///
    /// The distinction is the whole point: focus moves during transcription, and inserting into
    /// the newly focused window is how dictation ends up in the wrong chat.
    pub fn recording_target(&self) -> Option<&TargetFingerprint> {
        self.active.as_ref().and_then(|a| a.target.as_ref())
    }

    pub fn pill_visible(&self) -> bool {
        self.pill_visible
    }

    pub fn set_auto_show(&mut self, on: bool) {
        self.auto_show = on;
    }

    /// True once capture has started and before the session is finished.
    fn busy(&self) -> bool {
        !matches!(self.state, State::Idle | State::Armed)
    }

    /// Elapsed time of the active recording, for the duration watchdog.
    pub fn recording_elapsed(&self) -> Option<Duration> {
        match (self.state, &self.active) {
            (State::Recording, Some(a)) => Some(a.started_at.elapsed()),
            _ => None,
        }
    }

    pub fn handle(&mut self, intent: Intent) -> Effect {
        match intent {
            Intent::FocusGained(target) => self.on_focus_gained(target),
            Intent::FocusLost => self.on_focus_lost(),
            Intent::StartRequested(mode) => self.on_start(mode),
            Intent::StopRequested(mode) => self.on_stop(mode),
            Intent::Cancel => self.abort(AbortReason::UserCancelled),
            Intent::MaxDurationReached { session } => {
                if !self.is_current(session) || self.state != State::Recording {
                    return Effect::None;
                }
                self.stop_capture()
            }
            Intent::CaptureFinished { session, samples } => self.on_capture_finished(session, samples),
            Intent::TranscriptReady { session, text } => self.on_transcript(session, text),
            Intent::TranscriptFailed { session, error } => {
                if !self.is_current(session) {
                    return Effect::None;
                }
                self.abort(AbortReason::EngineFailed(error))
            }
            Intent::TargetValidated { session, still_valid } => {
                self.on_target_validated(session, still_valid)
            }
            Intent::InsertFinished { session } => {
                if !self.is_current(session) {
                    return Effect::None;
                }
                self.finish()
            }
        }
    }

    /// The guard that makes every async completion safe: results from a superseded session are
    /// dropped on the floor.
    fn is_current(&self, session: SessionId) -> bool {
        self.active.as_ref().is_some_and(|a| a.id == session)
    }

    fn on_focus_gained(&mut self, target: TargetFingerprint) -> Effect {
        self.focused = Some(target.clone());
        // A focus change mid-session must not disturb the recording in flight. The transcript
        // will be reconciled against the *recording* target at validation time.
        if self.busy() {
            return Effect::None;
        }
        if self.auto_show && target.adapter.allows_auto_show() {
            self.state = State::Armed;
            if !self.pill_visible {
                self.pill_visible = true;
                return Effect::ShowPill;
            }
        }
        Effect::None
    }

    fn on_focus_lost(&mut self) -> Effect {
        self.focused = None;
        if self.busy() {
            return Effect::None;
        }
        self.state = State::Idle;
        if self.pill_visible {
            self.pill_visible = false;
            return Effect::HidePill;
        }
        Effect::None
    }

    fn on_start(&mut self, mode: InitiationMode) -> Effect {
        // Double-start guard: a hotkey auto-repeat, or a click landing while a session is
        // already in flight, must not open a second recording.
        if self.busy() {
            return Effect::None;
        }
        let id = SessionId::next();
        self.active = Some(Active {
            id,
            mode,
            // Freeze the target now. Whatever gains focus later does not become the destination.
            target: self.focused.clone(),
            started_at: Instant::now(),
            transcript: None,
        });
        self.state = State::Recording;
        self.pill_visible = true;
        Effect::StartCapture(id)
    }

    fn on_stop(&mut self, mode: InitiationMode) -> Effect {
        let Some(active) = &self.active else {
            return Effect::None;
        };
        // A key-up only stops the session it belongs to. Without this, releasing the chord after
        // the user has separately clicked the mic would cut that recording short.
        if mode.ends_on_key_up() && active.mode != InitiationMode::HoldHotkey {
            return Effect::None;
        }
        // Stop is idempotent — the pill click and the key-up can both arrive.
        if self.state != State::Recording {
            return Effect::None;
        }
        self.stop_capture()
    }

    fn stop_capture(&mut self) -> Effect {
        let id = self.active.as_ref().expect("recording implies an active session").id;
        self.state = State::Finalizing;
        Effect::StopCapture(id)
    }

    fn on_capture_finished(&mut self, session: SessionId, samples: usize) -> Effect {
        if !self.is_current(session) || self.state != State::Finalizing {
            return Effect::None;
        }
        if samples == 0 {
            return self.abort(AbortReason::NoSpeechDetected);
        }
        self.state = State::Transcribing;
        Effect::Transcribe(session)
    }

    fn on_transcript(&mut self, session: SessionId, text: String) -> Effect {
        if !self.is_current(session) || self.state != State::Transcribing {
            return Effect::None;
        }
        let text = text.trim().to_string();
        if text.is_empty() {
            return self.abort(AbortReason::NoSpeechDetected);
        }
        if let Some(a) = self.active.as_mut() {
            a.transcript = Some(text);
        }
        // We do not type yet. The window that had focus 3 seconds ago may not be the window the
        // user is looking at now, and pasting dictation into the wrong chat is unrecoverable.
        self.state = State::ValidatingTarget;
        Effect::ValidateTarget(session)
    }

    fn on_target_validated(&mut self, session: SessionId, still_valid: bool) -> Effect {
        if !self.is_current(session) || self.state != State::ValidatingTarget {
            return Effect::None;
        }
        let text = self
            .active
            .as_ref()
            .and_then(|a| a.transcript.clone())
            .unwrap_or_default();

        if still_valid {
            self.state = State::Inserting;
            Effect::Insert { session, text }
        } else {
            // Keep the words — just do not put them somewhere the user did not ask for.
            self.state = State::Idle;
            let id = session;
            self.active = None;
            self.pill_visible = true;
            Effect::OfferManualPaste { session: id, text }
        }
    }

    fn abort(&mut self, reason: AbortReason) -> Effect {
        let Some(active) = self.active.take() else {
            // Cancel with nothing running still dismisses the pill.
            if self.pill_visible {
                self.pill_visible = false;
                self.state = State::Idle;
                return Effect::HidePill;
            }
            return Effect::None;
        };
        self.state = State::Idle;
        Effect::Abort {
            session: active.id,
            reason,
        }
    }

    fn finish(&mut self) -> Effect {
        self.active = None;
        // Return to Armed rather than Idle when a qualifying control still has focus, so the
        // pill stays available for the next utterance without a second click.
        let still_focused = self
            .focused
            .as_ref()
            .is_some_and(|t| self.auto_show && t.adapter.allows_auto_show());
        if still_focused {
            self.state = State::Armed;
            Effect::None
        } else {
            self.state = State::Idle;
            self.pill_visible = false;
            Effect::HidePill
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(adapter: AdapterKind) -> TargetFingerprint {
        TargetFingerprint {
            hwnd: 0x1234,
            pid: 42,
            runtime_id: vec![7, 7],
            class_name: "Edit".into(),
            adapter,
        }
    }

    fn other_target() -> TargetFingerprint {
        TargetFingerprint {
            hwnd: 0x9999,
            pid: 43,
            runtime_id: vec![8, 8],
            class_name: "Chrome_RenderWidgetHostHWND".into(),
            adapter: AdapterKind::Chromium,
        }
    }

    /// Drive a session all the way to insertion.
    fn run_to_insert(m: &mut SessionMachine) -> (SessionId, Effect) {
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        let Effect::StartCapture(id) = m.handle(Intent::StartRequested(InitiationMode::Pill)) else {
            panic!("expected capture to start");
        };
        m.handle(Intent::StopRequested(InitiationMode::Pill));
        m.handle(Intent::CaptureFinished { session: id, samples: 16_000 });
        m.handle(Intent::TranscriptReady { session: id, text: "مرحبا".into() });
        let effect = m.handle(Intent::TargetValidated { session: id, still_valid: true });
        (id, effect)
    }

    #[test]
    fn the_recording_target_is_frozen_at_start_not_read_at_insert_time() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        m.handle(Intent::StartRequested(InitiationMode::Pill));
        // User clicks into a different app mid-recording.
        m.handle(Intent::FocusGained(other_target()));
        assert_eq!(
            m.recording_target().map(|t| t.hwnd),
            Some(0x1234),
            "the destination must still be the field the user was dictating into"
        );
    }

    #[test]
    fn happy_path_inserts_the_transcript() {
        let mut m = SessionMachine::default();
        let (id, effect) = run_to_insert(&mut m);
        assert_eq!(effect, Effect::Insert { session: id, text: "مرحبا".into() });
        assert_eq!(m.state(), State::Inserting);
        m.handle(Intent::InsertFinished { session: id });
        assert_eq!(m.state(), State::Armed, "stays armed while the field still has focus");
    }

    #[test]
    fn a_late_result_from_a_superseded_session_is_discarded() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        let Effect::StartCapture(first) = m.handle(Intent::StartRequested(InitiationMode::Pill))
        else {
            panic!()
        };
        m.handle(Intent::Cancel);

        // Second recording starts before the first engine call comes back.
        let Effect::StartCapture(second) = m.handle(Intent::StartRequested(InitiationMode::Pill))
        else {
            panic!()
        };
        assert_ne!(first, second);

        let effect = m.handle(Intent::TranscriptReady {
            session: first,
            text: "stale".into(),
        });
        assert_eq!(effect, Effect::None, "the old transcript must never be inserted");
        assert_eq!(m.state(), State::Recording, "the new session is untouched");
    }

    #[test]
    fn a_second_start_while_recording_is_ignored() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        let first = m.handle(Intent::StartRequested(InitiationMode::Pill));
        let second = m.handle(Intent::StartRequested(InitiationMode::HoldHotkey));
        assert!(matches!(first, Effect::StartCapture(_)));
        assert_eq!(second, Effect::None, "hotkey repeat must not open a second recording");
    }

    #[test]
    fn stop_is_idempotent() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        m.handle(Intent::StartRequested(InitiationMode::Pill));
        let first = m.handle(Intent::StopRequested(InitiationMode::Pill));
        let second = m.handle(Intent::StopRequested(InitiationMode::Pill));
        assert!(matches!(first, Effect::StopCapture(_)));
        assert_eq!(second, Effect::None);
    }

    #[test]
    fn a_stray_key_up_does_not_cut_a_pill_started_recording() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        m.handle(Intent::StartRequested(InitiationMode::Pill));
        // User releases the push-to-talk chord they had pressed for an earlier session.
        let effect = m.handle(Intent::StopRequested(InitiationMode::HoldHotkey));
        assert_eq!(effect, Effect::None);
        assert_eq!(m.state(), State::Recording);
    }

    #[test]
    fn hold_hotkey_stops_on_key_up() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        m.handle(Intent::StartRequested(InitiationMode::HoldHotkey));
        let effect = m.handle(Intent::StopRequested(InitiationMode::HoldHotkey));
        assert!(matches!(effect, Effect::StopCapture(_)));
    }

    #[test]
    fn losing_the_target_offers_manual_paste_instead_of_typing_elsewhere() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        let Effect::StartCapture(id) = m.handle(Intent::StartRequested(InitiationMode::Pill))
        else {
            panic!()
        };
        m.handle(Intent::StopRequested(InitiationMode::Pill));
        m.handle(Intent::CaptureFinished { session: id, samples: 16_000 });
        // User alt-tabs into a different app while the model is running.
        m.handle(Intent::FocusGained(other_target()));
        m.handle(Intent::TranscriptReady { session: id, text: "سري".into() });
        let effect = m.handle(Intent::TargetValidated { session: id, still_valid: false });
        assert_eq!(
            effect,
            Effect::OfferManualPaste { session: id, text: "سري".into() },
            "the transcript must be offered, never typed into the new window"
        );
    }

    #[test]
    fn focus_changes_during_a_recording_do_not_disturb_it() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        m.handle(Intent::StartRequested(InitiationMode::Pill));
        assert_eq!(m.handle(Intent::FocusGained(other_target())), Effect::None);
        assert_eq!(m.handle(Intent::FocusLost), Effect::None);
        assert_eq!(m.state(), State::Recording);
    }

    #[test]
    fn unknown_and_terminal_controls_never_auto_show() {
        for adapter in [AdapterKind::Unknown, AdapterKind::Terminal] {
            let mut m = SessionMachine::default();
            let effect = m.handle(Intent::FocusGained(target(adapter)));
            assert_eq!(effect, Effect::None, "{adapter:?} must be fail-closed");
            assert!(!m.pill_visible());
        }
    }

    #[test]
    fn the_hotkey_still_works_on_a_control_that_cannot_auto_show() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Terminal)));
        let effect = m.handle(Intent::StartRequested(InitiationMode::HoldHotkey));
        assert!(matches!(effect, Effect::StartCapture(_)));
    }

    #[test]
    fn silence_aborts_rather_than_transcribing_nothing() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        let Effect::StartCapture(id) = m.handle(Intent::StartRequested(InitiationMode::Pill))
        else {
            panic!()
        };
        m.handle(Intent::StopRequested(InitiationMode::Pill));
        let effect = m.handle(Intent::CaptureFinished { session: id, samples: 0 });
        assert_eq!(
            effect,
            Effect::Abort { session: id, reason: AbortReason::NoSpeechDetected }
        );
        assert_eq!(m.state(), State::Idle);
    }

    #[test]
    fn an_empty_transcript_aborts() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        let Effect::StartCapture(id) = m.handle(Intent::StartRequested(InitiationMode::Pill))
        else {
            panic!()
        };
        m.handle(Intent::StopRequested(InitiationMode::Pill));
        m.handle(Intent::CaptureFinished { session: id, samples: 16_000 });
        let effect = m.handle(Intent::TranscriptReady { session: id, text: "   ".into() });
        assert_eq!(
            effect,
            Effect::Abort { session: id, reason: AbortReason::NoSpeechDetected }
        );
    }

    #[test]
    fn the_duration_cap_stops_capture_only_for_the_current_session() {
        let mut m = SessionMachine::default();
        m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit)));
        let Effect::StartCapture(id) = m.handle(Intent::StartRequested(InitiationMode::Pill))
        else {
            panic!()
        };
        let stale = SessionId(id.0 - 1);
        assert_eq!(m.handle(Intent::MaxDurationReached { session: stale }), Effect::None);
        assert!(matches!(
            m.handle(Intent::MaxDurationReached { session: id }),
            Effect::StopCapture(_)
        ));
    }

    #[test]
    fn auto_show_off_still_allows_hotkey_recording() {
        let mut m = SessionMachine::new(false);
        assert_eq!(
            m.handle(Intent::FocusGained(target(AdapterKind::Win32Edit))),
            Effect::None
        );
        assert!(!m.pill_visible());
        assert!(matches!(
            m.handle(Intent::StartRequested(InitiationMode::HoldHotkey)),
            Effect::StartCapture(_)
        ));
    }
}
