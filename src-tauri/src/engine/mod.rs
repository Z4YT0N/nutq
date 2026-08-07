//! Speech-to-text engines and the policy for falling between them.

pub mod audar;
pub mod sidecar;
pub mod whisper;

use anyhow::Result;

/// Which language the user is dictating. Audar and Whisper take this differently — Audar via its
/// prompt, Whisper via a language code — so it stays abstract here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub enum Lang {
    Arabic,
    English,
    /// Let the model decide.
    ///
    /// The default, on measurement rather than principle: on the spike sample, prompting Audar
    /// in Arabic produced output byte-identical to sending no system prompt at all, across Q4
    /// and Q8 and both offload settings. So the prompt buys nothing for Arabic, while leaving it
    /// off keeps the model free to follow Arabic/English code-switching mid-sentence — which is
    /// how Mahmoud actually dictates ("اعمل ديبلوي على Vercel").
    #[default]
    Auto,
}

impl Lang {
    /// ISO 639-1 code, or `auto`.
    pub fn code(self) -> &'static str {
        match self {
            Self::Arabic => "ar",
            Self::English => "en",
            Self::Auto => "auto",
        }
    }
}

pub trait SttEngine: Send {
    fn name(&self) -> &'static str;
    /// Start the sidecar if it is not already running and wait for the model to load.
    fn ensure_ready(&mut self) -> Result<()>;
    /// `wav` is a 16 kHz mono WAV blob.
    fn transcribe(&mut self, wav: &[u8], lang: Lang) -> Result<String>;
    fn shutdown(&mut self) -> Result<()>;
}

/// Why a transcription attempt failed. Determines whether it is worth trying the other engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// Could not start, or the process died. The other engine is very likely to do better.
    Unavailable,
    /// Ran but took too long, or returned something unusable.
    Retryable,
    /// The audio itself was rejected. Retrying elsewhere will not help.
    BadInput,
}

/// What the caller should do after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Re-run **this** utterance on the fallback engine.
    RetryOnFallback,
    /// The fallback also failed, or the input was bad. Surface the error.
    GiveUp,
}

/// Tracks primary-engine health across utterances.
///
/// The important property: a failure never costs the user their recording. The current audio is
/// retried on the fallback immediately, and only *then* does the breaker decide whether the
/// primary should stop being tried for subsequent utterances.
#[derive(Debug, Clone)]
pub struct FallbackPolicy {
    consecutive_failures: u32,
    threshold: u32,
    primary_healthy: bool,
}

impl Default for FallbackPolicy {
    fn default() -> Self {
        Self::new(2)
    }
}

impl FallbackPolicy {
    pub fn new(threshold: u32) -> Self {
        Self {
            consecutive_failures: 0,
            threshold,
            primary_healthy: true,
        }
    }

    /// Whether new utterances should still go to the primary engine.
    pub fn primary_healthy(&self) -> bool {
        self.primary_healthy
    }

    pub fn on_primary_success(&mut self) {
        self.consecutive_failures = 0;
        self.primary_healthy = true;
    }

    pub fn on_primary_failure(&mut self, kind: FailureKind) -> Decision {
        if kind == FailureKind::BadInput {
            // Not the engine's fault; do not hold it against the breaker.
            return Decision::GiveUp;
        }
        self.consecutive_failures += 1;
        // A dead process is decisive on its own — no need to make the user hit it twice.
        if kind == FailureKind::Unavailable || self.consecutive_failures >= self.threshold {
            self.primary_healthy = false;
        }
        Decision::RetryOnFallback
    }

    pub fn on_fallback_failure(&self) -> Decision {
        Decision::GiveUp
    }

    /// Re-arm the primary, e.g. when the user changes engines in settings or restarts the app.
    pub fn reset(&mut self) {
        self.consecutive_failures = 0;
        self.primary_healthy = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_retries_the_current_utterance_rather_than_dropping_it() {
        let mut p = FallbackPolicy::default();
        assert_eq!(
            p.on_primary_failure(FailureKind::Retryable),
            Decision::RetryOnFallback,
            "the user's recording must not be thrown away"
        );
    }

    #[test]
    fn one_retryable_failure_does_not_trip_the_breaker() {
        let mut p = FallbackPolicy::default();
        p.on_primary_failure(FailureKind::Retryable);
        assert!(p.primary_healthy(), "a single hiccup should not demote the better model");
    }

    #[test]
    fn two_retryable_failures_trip_the_breaker() {
        let mut p = FallbackPolicy::default();
        p.on_primary_failure(FailureKind::Retryable);
        p.on_primary_failure(FailureKind::Retryable);
        assert!(!p.primary_healthy());
    }

    #[test]
    fn a_dead_process_trips_the_breaker_immediately() {
        let mut p = FallbackPolicy::default();
        p.on_primary_failure(FailureKind::Unavailable);
        assert!(!p.primary_healthy(), "no point making the user hit a crash twice");
    }

    #[test]
    fn a_success_clears_accumulated_failures() {
        let mut p = FallbackPolicy::default();
        p.on_primary_failure(FailureKind::Retryable);
        p.on_primary_success();
        p.on_primary_failure(FailureKind::Retryable);
        assert!(p.primary_healthy(), "failures must be consecutive to count");
    }

    #[test]
    fn bad_input_is_not_blamed_on_the_engine() {
        let mut p = FallbackPolicy::default();
        assert_eq!(p.on_primary_failure(FailureKind::BadInput), Decision::GiveUp);
        assert!(p.primary_healthy());
    }

    #[test]
    fn resetting_re_arms_the_primary() {
        let mut p = FallbackPolicy::default();
        p.on_primary_failure(FailureKind::Unavailable);
        p.reset();
        assert!(p.primary_healthy());
    }
}
