//! Audio capture, playback, resampling, and local energy-based VAD for
//! Gemini Live (`16 kHz` PCM in, `24 kHz` PCM out, `20 ms` frames).

mod echo;
use echo::{Block, Echo};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::warn;

pub const INPUT_SAMPLE_RATE: u32 = 16_000;
pub const OUTPUT_SAMPLE_RATE: u32 = 24_000;
pub const FRAME_MS: u32 = 20;
pub const INPUT_FRAME_SAMPLES: usize = (INPUT_SAMPLE_RATE * FRAME_MS / 1000) as usize; // 320
const MAX_PLAYBACK_SAMPLES: usize = (OUTPUT_SAMPLE_RATE as usize) * 2; // 2 s cap

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("no default audio input device available")]
    NoInputDevice,
    #[error("no default audio output device available")]
    NoOutputDevice,
    #[error("audio stream error: {0}")]
    Stream(String),
}

/// Returns one 20 ms block of 16 kHz 16-bit mono PCM silence (640 bytes).
pub fn silence_chunk_20ms() -> Vec<u8> {
    vec![0u8; INPUT_FRAME_SAMPLES * 2]
}

/// Returns one 100 ms block of 16 kHz 16-bit mono PCM silence (3,200 bytes)
/// for Gemini Live Duplex keepalive during quiet periods.
pub fn silence_chunk_100ms() -> Vec<u8> {
    vec![0u8; INPUT_FRAME_SAMPLES * 5 * 2]
}

/// Generates a soft ~180 ms two-note chime encoded as 24 kHz 16-bit mono
/// little-endian PCM (ascending C5→E5 on connect, descending C5→G4 on stop).
pub fn chime_pcm24k_le(ascending: bool) -> Vec<u8> {
    let rate = OUTPUT_SAMPLE_RATE as f32;
    let total_frames = (rate * 0.18) as usize;
    let half = total_frames / 2;
    let (f1, f2) = if ascending {
        (523.25_f32, 659.25_f32)
    } else {
        (523.25_f32, 392.00_f32)
    };
    let amp = 0.22_f32;
    let mut out = Vec::with_capacity(total_frames * 2);
    for n in 0..total_frames {
        let freq = if n < half { f1 } else { f2 };
        let local = if n < half { n } else { n - half } as f32 / half.max(1) as f32;
        let attack = (local * 14.0).min(1.0);
        let release = ((1.0 - local) * 3.5).min(1.0);
        let sample = (2.0 * std::f32::consts::PI * freq * (n as f32) / rate).sin()
            * amp
            * attack
            * release;
        let s16 = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        out.extend_from_slice(&s16.to_le_bytes());
    }
    out
}

/// Linearly resamples mono `f32` audio (`-1.0..=1.0`) to `to_hz` and encodes as
/// little-endian signed 16-bit PCM bytes.
pub fn resample_f32_to_pcm16le(input: &[f32], from_hz: u32, to_hz: u32) -> Vec<u8> {
    if input.is_empty() || from_hz == 0 || to_hz == 0 {
        return Vec::new();
    }
    let ratio = from_hz as f64 / to_hz as f64;
    let out_len = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len * 2);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = (pos as usize).min(input.len() - 1);
        let next = (idx + 1).min(input.len() - 1);
        let frac = (pos - idx as f64) as f32;
        let sample = (input[idx] * (1.0 - frac) + input[next] * frac).clamp(-1.0, 1.0);
        let s16 = (sample * i16::MAX as f32) as i16;
        out.extend_from_slice(&s16.to_le_bytes());
    }
    out
}

/// Returns `(peak, rms)` normalized to `0.0..=1.0` for little-endian signed 16-bit PCM.
pub fn pcm16le_levels(bytes: &[u8]) -> (f32, f32) {
    let chunks = bytes.as_chunks::<2>().0;
    if chunks.is_empty() {
        return (0.0, 0.0);
    }
    let mut peak = 0.0_f32;
    let mut sum_sq = 0.0_f32;
    for &c in chunks {
        let v = (i16::from_le_bytes(c) as f32 / i16::MAX as f32).abs();
        if v > peak {
            peak = v;
        }
        sum_sq += v * v;
    }
    (peak, (sum_sq / chunks.len() as f32).sqrt())
}

/// Normalizes a buffered little-endian 16-bit PCM preview clip to a clear,
/// consistent loudness (~`-12.4 dBFS` active RMS, soft-limited below `0.98`
/// peak) so quiet Gemini voice presets are easy to compare during onboarding.
pub fn normalize_pcm16le_preview(bytes: &[u8]) -> Vec<u8> {
    const ACTIVE_FLOOR: f32 = 0.005;
    const MIN_ACTIVE_RMS: f32 = 0.003;
    const TARGET_RMS: f32 = 0.24;
    const MAX_GAIN: f32 = 6.0;
    const KNEE: f32 = 0.88;

    let chunks = bytes.as_chunks::<2>().0;
    if chunks.is_empty() {
        return Vec::new();
    }
    let mut active_sq = 0.0_f32;
    let mut active_count = 0usize;
    for &c in chunks {
        let v = i16::from_le_bytes(c) as f32 / i16::MAX as f32;
        if v.abs() >= ACTIVE_FLOOR {
            active_sq += v * v;
            active_count += 1;
        }
    }
    let active_rms = if active_count > 0 {
        (active_sq / active_count as f32).sqrt()
    } else {
        0.0
    };
    if active_rms < MIN_ACTIVE_RMS || active_rms >= TARGET_RMS {
        return bytes.to_vec();
    }
    let gain = (TARGET_RMS / active_rms).clamp(1.0, MAX_GAIN);
    let mut out = Vec::with_capacity(chunks.len() * 2);
    for &c in chunks {
        let x = (i16::from_le_bytes(c) as f32 / i16::MAX as f32) * gain;
        let a = x.abs();
        let limited = if a <= KNEE {
            x
        } else {
            let headroom = 0.98 - KNEE;
            x.signum() * (KNEE + headroom * ((a - KNEE) / headroom).tanh())
        };
        let s16 = (limited.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
        out.extend_from_slice(&s16.to_le_bytes());
    }
    out
}

/// Linearly resamples mono `i16` samples to `f32` at `to_hz`.
pub fn resample_i16_to_f32(input: &[i16], from_hz: u32, to_hz: u32) -> Vec<f32> {
    if input.is_empty() || from_hz == 0 || to_hz == 0 {
        return Vec::new();
    }
    let ratio = from_hz as f64 / to_hz as f64;
    let out_len = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = (pos as usize).min(input.len() - 1);
        let next = (idx + 1).min(input.len() - 1);
        let frac = (pos - idx as f64) as f32;
        let a = input[idx] as f32 / i16::MAX as f32;
        let b = input[next] as f32 / i16::MAX as f32;
        out.push((a * (1.0 - frac) + b * frac).clamp(-1.0, 1.0));
    }
    out
}

/// Fast energy-based local VAD that detects speech onset within ~40 ms
/// (2 consecutive loud 20 ms blocks) without calling any model.
#[derive(Debug, Clone)]
pub struct EnergyVad {
    threshold_rms: f32,
    onset_blocks: u8,
    loud_streak: u8,
    speaking: bool,
    quiet_streak: u8,
    hangover_blocks: u8,
}

impl Default for EnergyVad {
    fn default() -> Self {
        Self::new(0.025, 2, 13)
    }
}

impl EnergyVad {
    pub fn new(threshold_rms: f32, onset_blocks: u8, hangover_blocks: u8) -> Self {
        Self {
            threshold_rms,
            onset_blocks: onset_blocks.max(1),
            loud_streak: 0,
            speaking: false,
            quiet_streak: 0,
            hangover_blocks: hangover_blocks.max(1),
        }
    }

    /// Processes one block of mono `f32` samples. Returns `true` on the exact
    /// transition from silence to speech (speech onset).
    pub fn process(&mut self, samples: &[f32]) -> bool {
        self.process_with_echo_floor(samples, 0.0)
    }

    /// Playback-aware variant that raises the onset threshold proportionally
    /// above `playback_rms` so Gemini's own speaker output does not false-trigger
    /// local ducking, while louder user speech still lowers playback volume.
    pub fn process_with_echo_floor(&mut self, samples: &[f32], playback_rms: f32) -> bool {
        if samples.is_empty() {
            return false;
        }
        let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
        let rms = (sum_sq / samples.len() as f32).sqrt();
        let effective_threshold = self.threshold_rms.max(playback_rms * 1.8);
        if rms >= effective_threshold {
            self.quiet_streak = 0;
            self.loud_streak = self.loud_streak.saturating_add(1);
            if !self.speaking && self.loud_streak >= self.onset_blocks {
                self.speaking = true;
                return true;
            }
        } else {
            self.loud_streak = 0;
            if self.speaking {
                self.quiet_streak = self.quiet_streak.saturating_add(1);
                if self.quiet_streak >= self.hangover_blocks {
                    self.speaking = false;
                }
            }
        }
        false
    }

    pub fn is_speaking(&self) -> bool {
        self.speaking
    }
}

/// Bounded 24 kHz PCM playback buffer supporting instant flush, ducking, and
/// recent RMS tracking for playback-aware echo suppression.
#[derive(Debug, Clone)]
pub struct PlaybackQueue {
    buf: Arc<Mutex<VecDeque<i16>>>,
    recent_rms_bits: Arc<AtomicU32>,
    ducked: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
}

impl Default for PlaybackQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackQueue {
    pub fn new() -> Self {
        Self {
            buf: Arc::new(Mutex::new(VecDeque::with_capacity(OUTPUT_SAMPLE_RATE as usize))),
            recent_rms_bits: Arc::new(AtomicU32::new(0.0_f32.to_bits())),
            ducked: Arc::new(AtomicBool::new(false)),
            muted: Arc::new(AtomicBool::new(false)),
            volume_bits: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
        }
    }

    pub fn push_pcm24k_le(&self, bytes: &[u8]) {
        let mut q = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        for &chunk in bytes.as_chunks::<2>().0 {
            if q.len() >= MAX_PLAYBACK_SAMPLES {
                q.pop_front();
            }
            q.push_back(i16::from_le_bytes(chunk));
        }
    }

    /// Enqueues a soft local two-note confirmation chime (respects mute/volume).
    pub fn push_chime(&self, ascending: bool) {
        self.push_pcm24k_le(&chime_pcm24k_le(ascending));
    }

    pub fn pop_samples(&self, count: usize) -> Vec<i16> {
        let mut q = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        let n = count.min(q.len());
        let out: Vec<i16> = q.drain(..n).collect();
        let rms = if out.is_empty() {
            0.0_f32
        } else {
            let sum_sq: f32 = out
                .iter()
                .map(|&s| {
                    let v = s as f32 / i16::MAX as f32;
                    v * v
                })
                .sum();
            (sum_sq / out.len() as f32).sqrt()
        };
        self.recent_rms_bits.store(rms.to_bits(), Ordering::Relaxed);
        out
    }

    pub fn recent_rms(&self) -> f32 {
        f32::from_bits(self.recent_rms_bits.load(Ordering::Relaxed))
    }

    pub fn set_ducked(&self, ducked: bool) {
        self.ducked.store(ducked, Ordering::Relaxed);
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_volume(&self, volume: f32) {
        let clamped = volume.clamp(0.0, 1.0);
        self.volume_bits.store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        if self.muted.load(Ordering::Relaxed) {
            return 0.0;
        }
        let vol = f32::from_bits(self.volume_bits.load(Ordering::Relaxed));
        if self.ducked.load(Ordering::Relaxed) {
            vol * 0.25
        } else {
            vol
        }
    }

    pub fn flush(&self) {
        self.buf.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.recent_rms_bits
            .store(0.0_f32.to_bits(), Ordering::Relaxed);
    }

    pub fn len(&self) -> usize {
        self.buf.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Route {
    id: Option<u32>,
    rate: u32,
    channels: u16,
    format: SampleFormat,
}

fn route_changed(previous: &[Option<Route>; 2], current: &[Option<Route>; 2]) -> bool {
    previous != current
}

fn default_route(input: bool) -> Option<Route> {
    let host = cpal::default_host();
    let cfg = if input {
        host.default_input_device()?.default_input_config().ok()?
    } else {
        host.default_output_device()?.default_output_config().ok()?
    };
    #[cfg(target_os = "macos")]
    let id = coreaudio::audio_unit::macos_helpers::get_default_device_id(input);
    #[cfg(not(target_os = "macos"))]
    let id = None;
    Some(Route {
        id,
        rate: cfg.sample_rate().0,
        channels: cfg.channels(),
        format: cfg.sample_format(),
    })
}

/// Live CoreAudio capture & playback streams. Dropping stops both streams.
/// Wrapped in a `!Send` holder when kept on the audio thread; `PlaybackQueue`
/// is freely cloneable and `Send + Sync`.
pub struct AudioStreams {
    routes: [Option<Route>; 2],
    failed: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    input: Option<Stream>,
    output: Option<Stream>,
    input_desc: String,
    output_desc: String,
}

impl Drop for AudioStreams {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

impl AudioStreams {
    pub fn needs_reopen(&self) -> bool {
        self.failed.load(Ordering::Acquire)
            || route_changed(&self.routes, &[default_route(true), default_route(false)])
            || (self.input.is_none() && self.routes[0].is_some())
            || (self.output.is_none() && self.routes[1].is_some())
    }

    pub fn has_input(&self) -> bool {
        self.input.is_some()
    }

    pub fn has_output(&self) -> bool {
        self.output.is_some()
    }

    pub fn describe(&self) -> String {
        format!("in=[{}] out=[{}]", self.input_desc, self.output_desc)
    }
}

/// Plays a brief, gentle two-tone chime (440 Hz → 660 Hz, ~320 ms) through the
/// default macOS output device to verify audio playback and volume.
pub fn play_test_chime(volume: f32) -> Result<String, String> {
    let host = cpal::default_host();
    let dev = host
        .default_output_device()
        .ok_or_else(|| "No default audio output device found".to_string())?;
    let name = dev.name().unwrap_or_else(|_| "unknown".into());
    let supported = dev.default_output_config().map_err(|e| e.to_string())?;
    let fmt = supported.sample_format();
    let channels = supported.channels() as usize;
    let rate = supported.sample_rate().0 as f32;
    let desc = format!("{name} ({fmt:?}, {rate}Hz, {channels}ch)");
    let config: StreamConfig = supported.into();
    let gain = volume.clamp(0.0, 1.0) * 0.25;

    let total_frames = (rate * 0.34) as usize;
    let half = total_frames / 2;
    let idx = Arc::new(AtomicU32::new(0));
    let idx_cb = Arc::clone(&idx);

    let next_sample = move || -> f32 {
        let n = idx_cb.fetch_add(1, Ordering::Relaxed) as usize;
        if n >= total_frames {
            return 0.0;
        }
        let freq = if n < half { 523.25 } else { 659.25 };
        let env = {
            let local = if n < half { n } else { n - half } as f32 / half.max(1) as f32;
            let attack = (local * 12.0).min(1.0);
            let release = ((1.0 - local) * 4.0).min(1.0);
            attack * release
        };
        (2.0 * std::f32::consts::PI * freq * (n as f32) / rate).sin() * gain * env
    };

    let err_fn = |err| warn!(%err, "test chime output stream error");
    let stream = match fmt {
        SampleFormat::F32 => dev
            .build_output_stream(
                &config,
                move |data: &mut [f32], _| {
                    for frame in data.chunks_mut(channels.max(1)) {
                        frame.fill(next_sample());
                    }
                },
                err_fn,
                None,
            )
            .map_err(|e| e.to_string())?,
        SampleFormat::I16 => dev
            .build_output_stream(
                &config,
                move |data: &mut [i16], _| {
                    for frame in data.chunks_mut(channels.max(1)) {
                        let s = (next_sample() * i16::MAX as f32) as i16;
                        frame.fill(s);
                    }
                },
                err_fn,
                None,
            )
            .map_err(|e| e.to_string())?,
        other => return Err(format!("Unsupported output sample format: {other:?}")),
    };
    stream.play().map_err(|e| e.to_string())?;
    std::thread::sleep(std::time::Duration::from_millis(380));
    drop(stream);
    Ok(desc)
}

/// Opens the default macOS input/output streams if available.
/// Speaking ducks playback. Only explicit commands can pause a task by voice.
pub fn start_streams(mic_tx: mpsc::Sender<Vec<u8>>, playback: PlaybackQueue) -> AudioStreams {
    start_gated_streams(mic_tx, playback, Arc::new(AtomicBool::new(true)))
}

/// Zero muted samples at capture time so a later key press cannot expose queued audio.
pub fn start_gated_streams(
    mic_tx: mpsc::Sender<Vec<u8>>,
    playback: PlaybackQueue,
    transmit: Arc<AtomicBool>,
) -> AudioStreams {
    let host = cpal::default_host();
    let (tx, rx) = sync_channel::<Block>(32);
    let failed = Arc::new(AtomicBool::new(false));
    let stopped = Arc::new(AtomicBool::new(false));
    let worker_stop = stopped.clone();
    let worker_error = failed.clone();
    let pb = playback.clone();
    let input_route = default_route(true);
    playback.set_ducked(false);
    let worker = std::thread::Builder::new()
        .name("gemdive-echo".into())
        .spawn(move || {
            let mut vad = EnergyVad::default();
            let mut pending = Vec::with_capacity(INPUT_FRAME_SAMPLES);
            let mut process = || -> Result<(), String> {
                let mut echo = Echo::new()?;
                while let Ok(block) = rx.recv() {
                    if worker_stop.load(Ordering::Acquire) {
                        break;
                    }
                    echo.process(block, |clean| {
                        if worker_stop.load(Ordering::Acquire) {
                            return;
                        }
                        if vad.process(clean) {
                            pb.set_ducked(true);
                        } else if !vad.is_speaking() {
                            pb.set_ducked(false);
                        }
                        pending.extend_from_slice(clean);
                        if pending.len() == INPUT_FRAME_SAMPLES {
                            let pcm = resample_f32_to_pcm16le(
                                &pending,
                                INPUT_SAMPLE_RATE,
                                INPUT_SAMPLE_RATE,
                            );
                            let _ = mic_tx.try_send(pcm);
                            pending.clear();
                        }
                    })?;
                }
                Ok(())
            };
            if let Err(err) = process() {
                warn!(%err, "echo processing failed");
                worker_error.store(true, Ordering::Release);
            }
        });
    if worker.is_err() {
        failed.store(true, Ordering::Release);
    }
    let render = tx.clone();

    let mut input_desc = "none".to_string();
    let input = host.default_input_device().and_then(|dev| {
        let name = dev.name().unwrap_or_else(|_| "unknown".into());
        let supported = dev.default_input_config().ok()?;
        let fmt = supported.sample_format();
        let channels = supported.channels() as usize;
        let from_hz = supported.sample_rate().0;
        input_desc = format!("{name} ({fmt:?}, {from_hz}Hz, {channels}ch)");
        let config: StreamConfig = supported.into();
        let input_error = failed.clone();
        let err_fn = move |err| {
            input_error.store(true, Ordering::Release);
            warn!(%err, "audio input stream error");
        };
        let stream = match fmt {
            SampleFormat::F32 => dev
                .build_input_stream(
                    &config,
                    move |data: &[f32], _| {
                        let mut mono: Vec<f32> =
                            data.iter().step_by(channels.max(1)).copied().collect();
                        if !transmit.load(Ordering::Acquire) {
                            mono.fill(0.0)
                        }
                        let _ = tx.try_send(Block::Capture(mono, from_hz));
                    },
                    err_fn,
                    None,
                )
                .ok()?,
            SampleFormat::I16 => dev
                .build_input_stream(
                    &config,
                    move |data: &[i16], _| {
                        let mut mono: Vec<f32> = data
                            .iter()
                            .step_by(channels.max(1))
                            .map(|&s| s as f32 / i16::MAX as f32)
                            .collect();
                        if !transmit.load(Ordering::Acquire) {
                            mono.fill(0.0)
                        }
                        let _ = tx.try_send(Block::Capture(mono, from_hz));
                    },
                    err_fn,
                    None,
                )
                .ok()?,
            _ => {
                input_desc.push_str(" unsupported");
                return None;
            }
        };
        stream.play().ok()?;
        Some(stream)
    });

    let output_route = default_route(false);
    let (output, output_desc) = start_output(&playback, Some(render), failed.clone());
    AudioStreams {
        routes: [input_route, output_route],
        stopped,
        failed,
        input,
        output,
        input_desc,
        output_desc,
    }
}

// The onboarding check uses the normal speaker path without opening the mic.
fn start_output(
    playback: &PlaybackQueue,
    render: Option<SyncSender<Block>>,
    failed: Arc<AtomicBool>,
) -> (Option<Stream>, String) {
    let host = cpal::default_host();
    let mut output_desc = "none".to_string();
    let output = host.default_output_device().and_then(|dev| {
        let name = dev.name().unwrap_or_else(|_| "unknown".into());
        let supported = dev.default_output_config().ok()?;
        let fmt = supported.sample_format();
        let channels = supported.channels() as usize;
        let to_hz = supported.sample_rate().0;
        output_desc = format!("{name} ({fmt:?}, {to_hz}Hz, {channels}ch)");
        let config: StreamConfig = supported.into();
        let pb = playback.clone();
        let err_fn = move |err| {
            failed.store(true, Ordering::Release);
            warn!(%err, "audio output stream error");
        };
        // Feed exactly what reaches the output, including gain, ducking and silence.
        let fill = move |frames: usize| {
            let count = (frames * OUTPUT_SAMPLE_RATE as usize).div_ceil(to_hz as usize);
            let samples = pb.pop_samples(count);
            let mut mono = resample_i16_to_f32(&samples, OUTPUT_SAMPLE_RATE, to_hz);
            mono.resize(frames, 0.);
            let gain = pb.gain();
            for v in &mut mono {
                *v *= gain;
            }
            if let Some(tx) = &render {
                let _ = tx.try_send(Block::Render(mono.clone(), to_hz));
            }
            mono
        };
        let stream = match fmt {
            SampleFormat::F32 => dev
                .build_output_stream(
                    &config,
                    move |data: &mut [f32], _| {
                        let mono = fill(data.len() / channels.max(1));
                        for (frame, sample) in data.chunks_exact_mut(channels.max(1)).zip(mono) {
                            frame.fill(sample);
                        }
                    },
                    err_fn,
                    None,
                )
                .ok()?,
            SampleFormat::I16 => dev
                .build_output_stream(
                    &config,
                    move |data: &mut [i16], _| {
                        let mono = fill(data.len() / channels.max(1));
                        for (frame, sample) in data.chunks_exact_mut(channels.max(1)).zip(mono) {
                            frame.fill((sample * i16::MAX as f32) as i16);
                        }
                    },
                    err_fn,
                    None,
                )
                .ok()?,
            _ => {
                output_desc.push_str(" unsupported");
                return None;
            }
        };
        stream.play().ok()?;
        Some(stream)
    });

    (output, output_desc)
}

pub fn play_greeting(pcm: &[u8], volume: f32, cancelled: impl Fn() -> bool) -> Result<(), String> {
    let normalized = normalize_pcm16le_preview(pcm);
    let queue = PlaybackQueue::new();
    queue.set_volume(volume);
    let mut chunks = normalized
        .chunks(OUTPUT_SAMPLE_RATE as usize * 2)
        .peekable();
    // Pre-buffer up to 1 s before opening the output stream so the first syllable
    // is ready immediately when the first CoreAudio render callback fires.
    if let Some(first) = chunks.next() {
        queue.push_pcm24k_le(first);
    }
    let (stream, desc) = start_output(&queue, None, Arc::new(AtomicBool::new(false)));
    let _stream = stream.ok_or_else(|| format!("Cannot open audio output ({desc})"))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while chunks.peek().is_some() || !queue.is_empty() {
        if cancelled() {
            return Err("Voice test cancelled".into());
        }
        if std::time::Instant::now() >= deadline {
            return Err("The audio output device stalled".into());
        }
        // Keep a second queued so the callback never underruns between chunks.
        if queue.len() <= OUTPUT_SAMPLE_RATE as usize {
            if let Some(chunk) = chunks.next() {
                queue.push_pcm24k_le(chunk);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(150));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_preview_boosts_quiet_speech_without_clipping() {
        // Quiet 440 Hz tone at ~0.06 peak (~0.042 RMS) with leading silence.
        let mut pcm = vec![0u8; 400];
        for i in 0..4800 {
            let v = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 24_000.0).sin() * 0.06;
            pcm.extend_from_slice(&((v * i16::MAX as f32) as i16).to_le_bytes());
        }
        let (peak_before, rms_before) = pcm16le_levels(&pcm);
        let out = normalize_pcm16le_preview(&pcm);
        let (peak_after, rms_after) = pcm16le_levels(&out);
        assert!(rms_after > rms_before * 4.0, "expected boost: {rms_before} -> {rms_after}");
        assert!(peak_after > peak_before * 4.0);
        assert!(peak_after <= 0.99);

        // Pure silence is left untouched (no noise-floor amplification).
        let silence = vec![0u8; 960];
        assert_eq!(normalize_pcm16le_preview(&silence), silence);
    }

    #[test]
    fn detects_headset_handoff_and_bluetooth_profile_changes() {
        let speaker = Route {
            id: Some(1),
            rate: 48000,
            channels: 2,
            format: SampleFormat::F32,
        };
        let headphones = Route {
            id: Some(2),
            ..speaker.clone()
        };
        let hands_free = Route {
            rate: 16000,
            channels: 1,
            ..headphones.clone()
        };
        let initial = [None, Some(speaker)];
        let paired = [None, Some(headphones)];
        let call = [Some(hands_free.clone()), Some(hands_free)];
        assert!(!route_changed(&paired, &paired));
        assert!(route_changed(&initial, &paired));
        assert!(route_changed(&paired, &call));
        assert!(route_changed(&call, &initial));
    }

    #[test]
    #[ignore = "requires a default audio output device"]
    fn greeting_drains_through_the_output_callback() {
        let pcm = vec![0; OUTPUT_SAMPLE_RATE as usize * 5];
        play_greeting(&pcm, 0.0, || false).unwrap();
    }

    #[test]
    fn silence_chunk_is_exact_20ms_16khz_pcm() {
        assert_eq!(silence_chunk_20ms().len(), 640);
        assert!(silence_chunk_20ms().iter().all(|&b| b == 0));
        assert_eq!(silence_chunk_100ms().len(), 3_200);
        assert!(silence_chunk_100ms().iter().all(|&b| b == 0));
    }

    #[test]
    fn chime_pcm24k_is_non_empty_even_bytes_and_audible() {
        let up = chime_pcm24k_le(true);
        let down = chime_pcm24k_le(false);
        assert_eq!(up.len() % 2, 0);
        assert_eq!(up.len(), down.len());
        assert!(up.len() > 8_000);
        assert_ne!(up, down);
    }

    #[test]
    fn vad_triggers_on_consecutive_loud_blocks() {
        let mut vad = EnergyVad::new(0.02, 2, 3);
        let quiet = vec![0.001_f32; 320];
        let loud = vec![0.1_f32; 320];
        assert!(!vad.process(&quiet));
        assert!(!vad.process(&loud));
        assert!(vad.process(&loud)); // onset on 2nd consecutive block
        assert!(!vad.process(&loud)); // stays speaking, no duplicate onset
        assert!(vad.is_speaking());
        for _ in 0..3 {
            vad.process(&quiet);
        }
        assert!(!vad.is_speaking());
    }

    #[test]
    fn resampler_and_playback_queue_flush() {
        let pcm = resample_f32_to_pcm16le(&vec![0.5; 480], 48_000, 16_000);
        assert_eq!(pcm.len(), 160 * 2);

        let q = PlaybackQueue::new();
        q.push_pcm24k_le(&pcm);
        assert_eq!(q.len(), 160);
        q.flush();
        assert!(q.is_empty());
        assert_eq!(q.recent_rms(), 0.0);
    }

    #[test]
    fn playback_echo_suppresses_false_vad_while_barge_in_triggers() {
        let mut vad = EnergyVad::new(0.02, 2, 3);
        let echo = vec![0.12_f32; 320];
        let barge_in = vec![0.35_f32; 320];
        // Speaker playing at 0.15 RMS → threshold raised to 0.27; 0.12 echo ignored.
        assert!(!vad.process_with_echo_floor(&echo, 0.15));
        assert!(!vad.process_with_echo_floor(&echo, 0.15));
        assert!(!vad.is_speaking());
        // Loud user barge-in (0.35 >= 0.27) triggers on 2nd block.
        assert!(!vad.process_with_echo_floor(&barge_in, 0.15));
        assert!(vad.process_with_echo_floor(&barge_in, 0.15));
    }
}
