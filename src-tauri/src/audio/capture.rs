//! Microphone capture.
//!
//! `cpal::Stream` is `!Send` on Windows, so the stream lives on a dedicated worker thread and
//! everything else talks to it over channels. The worker also owns the pre-roll ring buffer: it
//! starts filling when the recorder is *armed* (a text field gained focus, or the hotkey went
//! down) rather than at process start, so the microphone is not held open all day.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use super::vad::{SpeechGate, FRAME};
use super::{MAX_RECORDING_SAMPLES, POST_ROLL_SAMPLES, PRE_ROLL_SAMPLES, SAMPLE_RATE};

/// What the caller asks the capture thread to do.
enum Command {
    /// Open the device and start filling the pre-roll buffer.
    Arm,
    /// Begin keeping audio. Pre-roll already in the buffer is retained.
    Start,
    /// Stop keeping audio and return what was captured.
    Stop,
    /// Close the device.
    Disarm,
    Shutdown,
}

/// What the capture thread reports back.
#[derive(Debug)]
pub enum Event {
    /// Input level for the meter, 0.0–1.0, one per ~20 ms frame.
    Level(f32),
    /// A recording finished. `pcm` is 16 kHz mono; empty when the speech gate rejected it.
    Captured { pcm: Vec<i16>, had_speech: bool },
    /// The hard duration cap fired and capture stopped on its own.
    MaxDurationReached,
    Error(String),
}

/// Handle to the capture thread. Cheap to clone the sender side; the receiver is single-consumer.
pub struct Recorder {
    tx: Sender<Command>,
    pub events: Receiver<Event>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Recorder {
    pub fn spawn() -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("nutq-audio".into())
            .spawn(move || worker(rx, event_tx))
            .context("spawning the audio worker")?;
        Ok(Self {
            tx,
            events,
            handle: Some(handle),
        })
    }

    pub fn arm(&self) -> Result<()> {
        self.send(Command::Arm)
    }
    pub fn start(&self) -> Result<()> {
        self.send(Command::Start)
    }
    pub fn stop(&self) -> Result<()> {
        self.send(Command::Stop)
    }
    pub fn disarm(&self) -> Result<()> {
        self.send(Command::Disarm)
    }

    fn send(&self, cmd: Command) -> Result<()> {
        self.tx
            .send(cmd)
            .map_err(|_| anyhow!("audio worker is gone"))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Ring buffer holding the most recent `capacity` samples.
struct PreRoll {
    buf: Vec<i16>,
    head: usize,
    filled: usize,
}

impl PreRoll {
    fn new(capacity: usize) -> Self {
        Self {
            buf: vec![0; capacity],
            head: 0,
            filled: 0,
        }
    }

    fn push(&mut self, samples: &[i16]) {
        for &s in samples {
            self.buf[self.head] = s;
            self.head = (self.head + 1) % self.buf.len();
            self.filled = (self.filled + 1).min(self.buf.len());
        }
    }

    /// Oldest-to-newest contents.
    fn drain_ordered(&mut self) -> Vec<i16> {
        let n = self.filled;
        let mut out = Vec::with_capacity(n);
        let start = (self.head + self.buf.len() - n) % self.buf.len();
        for i in 0..n {
            out.push(self.buf[(start + i) % self.buf.len()]);
        }
        self.head = 0;
        self.filled = 0;
        out
    }

    fn clear(&mut self) {
        self.head = 0;
        self.filled = 0;
    }
}

#[derive(PartialEq)]
enum Phase {
    Idle,
    Armed,
    Recording,
    /// Capture stopped, collecting the post-roll tail.
    Trailing(usize),
}

fn worker(rx: Receiver<Command>, events: Sender<Event>) {
    let mut stream: Option<cpal::Stream> = None;
    let mut phase = Phase::Idle;
    let mut pre_roll = PreRoll::new(PRE_ROLL_SAMPLES);
    let mut recording: Vec<i16> = Vec::new();
    let mut gate = SpeechGate::default();
    let mut pending: Option<Receiver<Vec<i16>>> = None;

    loop {
        match rx.try_recv() {
            Ok(Command::Arm) => {
                if stream.is_none() {
                    match open_stream() {
                        Ok((s, pcm_rx)) => {
                            if let Err(e) = s.play() {
                                let _ = events.send(Event::Error(format!("stream play: {e}")));
                            } else {
                                stream = Some(s);
                                pending = Some(pcm_rx);
                                phase = Phase::Armed;
                            }
                        }
                        Err(e) => {
                            let _ = events.send(Event::Error(format!("microphone: {e:#}")));
                        }
                    }
                } else {
                    phase = Phase::Armed;
                }
            }
            Ok(Command::Start) => {
                recording = pre_roll.drain_ordered();
                gate = SpeechGate::default();
                phase = Phase::Recording;
            }
            Ok(Command::Stop) => {
                if phase == Phase::Recording {
                    phase = Phase::Trailing(POST_ROLL_SAMPLES);
                }
            }
            Ok(Command::Disarm) => {
                stream = None;
                pending = None;
                pre_roll.clear();
                phase = Phase::Idle;
            }
            Ok(Command::Shutdown) => return,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return,
        }

        let Some(pcm_rx) = pending.as_ref() else {
            thread::sleep(std::time::Duration::from_millis(10));
            continue;
        };

        match pcm_rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(chunk) => {
                for frame in chunk.chunks(FRAME) {
                    let level = gate.push(frame);
                    match phase {
                        Phase::Armed => {
                            pre_roll.push(frame);
                        }
                        Phase::Recording => {
                            recording.extend_from_slice(frame);
                            let _ = events.send(Event::Level(level));
                            if recording.len() >= MAX_RECORDING_SAMPLES {
                                phase = Phase::Trailing(0);
                                let _ = events.send(Event::MaxDurationReached);
                                break;
                            }
                        }
                        Phase::Trailing(remaining) => {
                            let take = frame.len().min(remaining);
                            recording.extend_from_slice(&frame[..take]);
                            phase = Phase::Trailing(remaining - take);
                        }
                        Phase::Idle => {}
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = events.send(Event::Error("capture stream ended".into()));
                stream = None;
                pending = None;
                phase = Phase::Idle;
            }
        }

        if let Phase::Trailing(0) = phase {
            let had_speech = gate.has_speech();
            let pcm = std::mem::take(&mut recording);
            let _ = events.send(Event::Captured {
                pcm: if had_speech { pcm } else { Vec::new() },
                had_speech,
            });
            pre_roll.clear();
            phase = Phase::Armed;
        }
    }
}

/// Open the default input device, converting whatever it gives us to 16 kHz mono i16.
fn open_stream() -> Result<(cpal::Stream, Receiver<Vec<i16>>)> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| anyhow!("no input device"))?;
    let config = device
        .default_input_config()
        .context("reading the default input config")?;

    let in_rate = config.sample_rate().0;
    let channels = config.channels() as usize;
    tracing::info!(
        device = device.name().unwrap_or_default(),
        in_rate,
        channels,
        format = ?config.sample_format(),
        "input device"
    );
    let (tx, rx) = mpsc::channel();

    let mut resampler = Resampler::new(in_rate, SAMPLE_RATE);
    let err_tx = tx.clone();
    let on_error = move |e| {
        // The channel closing is how the worker learns the device died.
        let _ = &err_tx;
        tracing::error!("audio stream error: {e}");
    };

    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &config.into(),
            move |data: &[f32], _| {
                let mono = downmix(data, channels);
                let _ = tx.send(resampler.process(&mono));
            },
            on_error,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream(
            &config.into(),
            move |data: &[i16], _| {
                let as_f32: Vec<f32> = data.iter().map(|&s| s as f32 / i16::MAX as f32).collect();
                let mono = downmix(&as_f32, channels);
                let _ = tx.send(resampler.process(&mono));
            },
            on_error,
            None,
        ),
        cpal::SampleFormat::U16 => device.build_input_stream(
            &config.into(),
            move |data: &[u16], _| {
                let as_f32: Vec<f32> = data
                    .iter()
                    .map(|&s| (s as f32 - 32768.0) / 32768.0)
                    .collect();
                let mono = downmix(&as_f32, channels);
                let _ = tx.send(resampler.process(&mono));
            },
            on_error,
            None,
        ),
        other => return Err(anyhow!("unsupported sample format {other:?}")),
    }
    .context("building the input stream")?;

    Ok((stream, rx))
}

fn downmix(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

/// Rate conversion with a one-pole low-pass ahead of decimation.
///
/// The filter is the point: dropping samples from 48 kHz to 16 kHz without it folds everything
/// above 8 kHz back into the speech band as aliasing, which is exactly the range that carries
/// Arabic fricatives (س، ش، ص، ث). A cheap filter here is worth more than an expensive
/// interpolator.
struct Resampler {
    ratio: f64,
    position: f64,
    /// One sample of history for linear interpolation across callback boundaries.
    last: f32,
    lp: f32,
    alpha: f32,
    passthrough: bool,
}

impl Resampler {
    fn new(in_rate: u32, out_rate: u32) -> Self {
        // Cutoff a little under Nyquist of the output rate.
        let cutoff = (out_rate as f32 / 2.0) * 0.9;
        let dt = 1.0 / in_rate as f32;
        let rc = 1.0 / (2.0 * std::f32::consts::PI * cutoff);
        Self {
            ratio: in_rate as f64 / out_rate as f64,
            position: 0.0,
            last: 0.0,
            lp: 0.0,
            alpha: dt / (rc + dt),
            passthrough: in_rate == out_rate,
        }
    }

    fn process(&mut self, input: &[f32]) -> Vec<i16> {
        if self.passthrough {
            return input.iter().map(to_i16).collect();
        }
        let mut filtered = Vec::with_capacity(input.len());
        for &s in input {
            self.lp += self.alpha * (s - self.lp);
            filtered.push(self.lp);
        }

        let mut out = Vec::with_capacity((filtered.len() as f64 / self.ratio) as usize + 1);
        while self.position < filtered.len() as f64 {
            let i = self.position as usize;
            let frac = (self.position - i as f64) as f32;
            let a = if i == 0 { self.last } else { filtered[i - 1] };
            let b = filtered[i];
            out.push(to_i16(&(a + (b - a) * frac)));
            self.position += self.ratio;
        }
        self.position -= filtered.len() as f64;
        self.last = *filtered.last().unwrap_or(&self.last);
        out
    }
}

fn to_i16(sample: &f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_roll_returns_the_most_recent_samples_in_order() {
        let mut r = PreRoll::new(4);
        r.push(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(r.drain_ordered(), vec![3, 4, 5, 6]);
    }

    #[test]
    fn a_partially_filled_pre_roll_yields_only_what_it_has() {
        let mut r = PreRoll::new(8);
        r.push(&[1, 2, 3]);
        assert_eq!(r.drain_ordered(), vec![1, 2, 3]);
    }

    #[test]
    fn draining_the_pre_roll_empties_it() {
        let mut r = PreRoll::new(4);
        r.push(&[1, 2, 3, 4]);
        r.drain_ordered();
        assert!(r.drain_ordered().is_empty());
    }

    #[test]
    fn matching_rates_pass_straight_through() {
        let mut r = Resampler::new(SAMPLE_RATE, SAMPLE_RATE);
        let out = r.process(&[1.0, -1.0, 0.5]);
        assert_eq!(out, vec![i16::MAX, -i16::MAX, 16383]);
    }

    #[test]
    fn downsampling_produces_the_expected_sample_count() {
        let mut r = Resampler::new(48_000, 16_000);
        // One second of 48 kHz input should yield ~16 000 samples out.
        let input = vec![0.0f32; 48_000];
        let out = r.process(&input);
        assert!(
            (out.len() as i64 - 16_000).abs() <= 2,
            "expected ~16000, got {}",
            out.len()
        );
    }

    #[test]
    fn resampling_is_continuous_across_callback_boundaries() {
        let mut r = Resampler::new(48_000, 16_000);
        let chunk = vec![0.0f32; 4_800]; // 100 ms
        let mut total = 0;
        for _ in 0..10 {
            total += r.process(&chunk).len();
        }
        assert!(
            (total as i64 - 16_000).abs() <= 2,
            "ten 100 ms chunks should still total ~16000, got {total}"
        );
    }

    #[test]
    fn stereo_is_averaged_to_mono() {
        assert_eq!(downmix(&[1.0, 0.0, 0.5, 0.5], 2), vec![0.5, 0.5]);
        assert_eq!(downmix(&[0.25, 0.75], 1), vec![0.25, 0.75]);
    }

    #[test]
    fn the_low_pass_attenuates_content_above_the_output_nyquist() {
        let mut r = Resampler::new(48_000, 16_000);
        // 12 kHz tone: above the 8 kHz Nyquist of 16 kHz output, so it must not survive at full
        // amplitude and fold back into the speech band.
        let tone: Vec<f32> = (0..4_800)
            .map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 12_000.0 / 48_000.0).sin())
            .collect();
        let out = r.process(&tone);
        let peak = out.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(
            peak < (i16::MAX as u16) / 2,
            "12 kHz should be attenuated well below full scale, peak was {peak}"
        );
    }
}
