//! Speech detection and endpointing.
//!
//! This is deliberately conservative. Its job is not to decide *what* is speech — the model does
//! that — but to answer two narrow questions: "did the user say anything at all?" and "how loud
//! is the input right now?" (for the level meter). Aggressive gating here would clip the quiet
//! Arabic consonants that make dialect transcription hard in the first place.

/// Root-mean-square level of a frame, normalised to 0.0–1.0.
pub fn rms(frame: &[i16]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let sum: f64 = frame.iter().map(|&s| (s as f64) * (s as f64)).sum();
    ((sum / frame.len() as f64).sqrt() / i16::MAX as f64) as f32
}

/// Frame size used for level and speech decisions. 20 ms at 16 kHz.
pub const FRAME: usize = 320;

/// Below this RMS a frame is treated as silence.
///
/// Low on purpose: a laptop's own fan and keyboard sit around 0.005–0.01, while even whispered
/// speech clears 0.02. Erring quiet costs a little wasted inference; erring loud drops words.
pub const SILENCE_RMS: f32 = 0.015;

/// A recording with less speech than this is treated as an accidental trigger.
pub const MIN_SPEECH_MS: u32 = 300;

/// Tracks whether a recording contains enough speech to be worth sending to an engine.
#[derive(Debug, Default, Clone, Copy)]
pub struct SpeechGate {
    speech_frames: u32,
    total_frames: u32,
    peak: f32,
}

impl SpeechGate {
    pub fn push(&mut self, frame: &[i16]) -> f32 {
        let level = rms(frame);
        self.total_frames += 1;
        if level >= SILENCE_RMS {
            self.speech_frames += 1;
        }
        self.peak = self.peak.max(level);
        level
    }

    pub fn speech_ms(&self) -> u32 {
        self.speech_frames * (FRAME as u32 * 1000 / super::SAMPLE_RATE)
    }

    pub fn peak(&self) -> f32 {
        self.peak
    }

    /// Whether this recording is worth the round trip to a model.
    pub fn has_speech(&self) -> bool {
        self.speech_ms() >= MIN_SPEECH_MS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize, amplitude: i16) -> Vec<i16> {
        (0..n)
            .map(|i| ((i as f32 * 0.3).sin() * amplitude as f32) as i16)
            .collect()
    }

    #[test]
    fn silence_reads_as_zero() {
        assert_eq!(rms(&[0i16; FRAME]), 0.0);
        assert_eq!(rms(&[]), 0.0);
    }

    #[test]
    fn a_loud_frame_approaches_one() {
        let level = rms(&[i16::MAX; FRAME]);
        assert!(level > 0.99, "got {level}");
    }

    #[test]
    fn room_noise_does_not_count_as_speech() {
        let mut gate = SpeechGate::default();
        // ~0.006 RMS, typical of fan noise.
        for _ in 0..100 {
            gate.push(&tone(FRAME, 300));
        }
        assert!(!gate.has_speech(), "peak was {}", gate.peak());
    }

    #[test]
    fn half_a_second_of_speech_passes_the_gate() {
        let mut gate = SpeechGate::default();
        for _ in 0..25 {
            gate.push(&tone(FRAME, 8000));
        }
        assert!(gate.has_speech());
        assert!(gate.speech_ms() >= MIN_SPEECH_MS);
    }

    #[test]
    fn a_single_click_is_not_enough() {
        let mut gate = SpeechGate::default();
        gate.push(&tone(FRAME, 20_000));
        for _ in 0..50 {
            gate.push(&[0i16; FRAME]);
        }
        assert!(!gate.has_speech(), "one loud frame must not trigger a transcription");
    }
}
