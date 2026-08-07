//! Microphone capture and endpointing.

pub mod capture;
pub mod vad;

/// Everything downstream — Audar, Whisper, the WAV we POST — is 16 kHz mono.
pub const SAMPLE_RATE: u32 = 16_000;

/// How much audio before the start signal is kept.
///
/// Without this the first syllable is lost: there is real latency between deciding to speak and
/// the key going down, and WASAPI needs time to spin the stream up. The buffer only fills while
/// the recorder is *armed*, so the microphone is not held open all the time.
pub const PRE_ROLL_MS: u32 = 700;

/// Trailing audio kept after the stop signal, so a word still being finished is not clipped.
pub const POST_ROLL_MS: u32 = 250;

/// Hard cap on one recording.
///
/// Audar's context is 30 s. We stop below it rather than silently splitting: an energy gate
/// clips quiet Arabic consonants and can cut mid-word, and independent chunks lose the
/// code-switching context that makes this model worth using.
pub const MAX_RECORDING_MS: u32 = 28_000;

const fn samples_for_ms(ms: u32) -> usize {
    (SAMPLE_RATE as usize * ms as usize) / 1000
}

pub const PRE_ROLL_SAMPLES: usize = samples_for_ms(PRE_ROLL_MS);
pub const POST_ROLL_SAMPLES: usize = samples_for_ms(POST_ROLL_MS);
pub const MAX_RECORDING_SAMPLES: usize = samples_for_ms(MAX_RECORDING_MS);

/// Encode 16 kHz mono PCM as a WAV container.
///
/// The sidecars take a WAV blob, and building it in memory avoids a temp file per utterance —
/// which also keeps dictated audio off disk.
pub fn pcm_to_wav(pcm: &[i16]) -> anyhow::Result<Vec<u8>> {
    use std::io::Cursor;

    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut buf = Cursor::new(Vec::with_capacity(44 + pcm.len() * 2));
    {
        let mut writer = hound::WavWriter::new(&mut buf, spec)?;
        for &s in pcm {
            writer.write_sample(s)?;
        }
        writer.finalize()?;
    }
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_declares_16k_mono() {
        let wav = pcm_to_wav(&[0i16; 1600]).unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        // channels @ 22, sample rate @ 24 (little-endian)
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            SAMPLE_RATE
        );
    }

    #[test]
    fn the_recording_cap_stays_under_audars_context_window() {
        assert!(MAX_RECORDING_MS < 30_000, "must leave headroom below the 30 s window");
        assert_eq!(MAX_RECORDING_SAMPLES, 448_000);
    }
}
