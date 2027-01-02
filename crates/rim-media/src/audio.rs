use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, OutputCallbackInfo, Stream, StreamConfig};

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;
pub const AUDIO_RING_CAPACITY_SAMPLES: usize = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioBackend {
    PipeWire,
    Cpal,
    Silent,
}

impl AudioBackend {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PipeWire => "PipeWire",
            Self::Cpal => "CPAL",
            Self::Silent => "Silent",
        }
    }
}

pub struct AudioRingBuffer {
    buf: Box<[UnsafeCell<f32>]>,
    mask: usize,
    write_pos: AtomicU64,
    read_pos: AtomicU64,
    discard_until: AtomicU64,
}

unsafe impl Send for AudioRingBuffer {}
unsafe impl Sync for AudioRingBuffer {}

impl AudioRingBuffer {
    pub fn new(capacity_samples: usize) -> Self {
        let cap = capacity_samples.max(256).next_power_of_two();
        let mut vec = Vec::with_capacity(cap);
        for _ in 0..cap {
            vec.push(UnsafeCell::new(0.0));
        }
        Self {
            buf: vec.into_boxed_slice(),
            mask: cap - 1,
            write_pos: AtomicU64::new(0),
            read_pos: AtomicU64::new(0),
            discard_until: AtomicU64::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    pub fn available_read(&self) -> usize {
        let w = self.write_pos.load(Ordering::Acquire);
        let r = self.read_pos.load(Ordering::Acquire);
        let d = self.discard_until.load(Ordering::Acquire);
        w.saturating_sub(r.max(d)) as usize
    }

    pub fn available_write(&self) -> usize {
        let w = self.write_pos.load(Ordering::Relaxed);
        let r = self.read_pos.load(Ordering::Acquire);
        let used = w.saturating_sub(r) as usize;
        self.buf.len().saturating_sub(used)
    }

    pub fn push_interleaved(&self, samples: &[f32]) -> usize {
        let w = self.write_pos.load(Ordering::Relaxed);
        let r = self.read_pos.load(Ordering::Acquire);
        let free = self.buf.len().saturating_sub(w.saturating_sub(r) as usize);
        let count = samples.len().min(free);
        if count == 0 {
            return 0;
        }
        let mut idx = (w as usize) & self.mask;
        for &sample in &samples[..count] {
            unsafe {
                *self.buf[idx].get() = sample;
            }
            idx = (idx + 1) & self.mask;
        }
        self.write_pos
            .store(w.wrapping_add(count as u64), Ordering::Release);
        count
    }

    pub fn pop_interleaved(&self, out: &mut [f32]) -> usize {
        let mut r = self.read_pos.load(Ordering::Relaxed);
        let d = self.discard_until.load(Ordering::Acquire);
        if r < d {
            r = d;
            self.read_pos.store(r, Ordering::Release);
        }
        let w = self.write_pos.load(Ordering::Acquire);
        let avail = w.saturating_sub(r) as usize;
        let count = out.len().min(avail);
        if count == 0 {
            return 0;
        }
        let mut idx = (r as usize) & self.mask;
        for slot in &mut out[..count] {
            *slot = unsafe { *self.buf[idx].get() };
            idx = (idx + 1) & self.mask;
        }
        self.read_pos
            .store(r.wrapping_add(count as u64), Ordering::Release);
        count
    }

    pub fn clear(&self) {
        let w = self.write_pos.load(Ordering::Relaxed);
        self.discard_until.store(w, Ordering::Release);
    }

    pub fn force_reset_stopped(&self) {
        let w = self.write_pos.load(Ordering::Relaxed);
        self.discard_until.store(w, Ordering::Release);
        self.read_pos.store(w, Ordering::Release);
    }
}

struct SharedAudioState {
    ring: AudioRingBuffer,
    epoch: Instant,
    sample_rate: u32,
    channels: u16,
    playing: AtomicBool,
    muted: AtomicBool,
    volume_bits: AtomicU32,
    frames_played: AtomicU64,
    audio_base_pts_us: AtomicI64,
    has_audio_pts: AtomicBool,
    last_cb_mono_us: AtomicI64,
    last_latency_us: AtomicI64,
    wall_base_pts_us: AtomicI64,
    wall_start_mono_us: AtomicI64,
    stream_active: AtomicBool,
    audio_eos: AtomicBool,
}

impl SharedAudioState {
    fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            ring: AudioRingBuffer::new(AUDIO_RING_CAPACITY_SAMPLES),
            epoch: Instant::now(),
            sample_rate: sample_rate.max(8_000),
            channels: channels.max(1),
            playing: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            frames_played: AtomicU64::new(0),
            audio_base_pts_us: AtomicI64::new(0),
            has_audio_pts: AtomicBool::new(false),
            last_cb_mono_us: AtomicI64::new(0),
            last_latency_us: AtomicI64::new(0),
            wall_base_pts_us: AtomicI64::new(0),
            wall_start_mono_us: AtomicI64::new(0),
            stream_active: AtomicBool::new(false),
            audio_eos: AtomicBool::new(false),
        }
    }

    fn mono_us(&self) -> i64 {
        self.epoch.elapsed().as_micros() as i64
    }

    fn target_gain(&self) -> f32 {
        if !self.playing.load(Ordering::Relaxed) || self.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            f32::from_bits(self.volume_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0)
        }
    }
}

pub struct AudioSink {
    shared: Arc<SharedAudioState>,
    stream: Option<Stream>,
    backend: AudioBackend,
}

impl AudioSink {
    pub fn open(enable_hardware: bool) -> Self {
        if !enable_hardware {
            return Self::silent();
        }
        if let Some(sink) = try_open_backend() {
            return sink;
        }
        Self::silent()
    }

    pub fn silent() -> Self {
        Self {
            shared: Arc::new(SharedAudioState::new(AUDIO_SAMPLE_RATE, AUDIO_CHANNELS)),
            stream: None,
            backend: AudioBackend::Silent,
        }
    }

    pub fn backend(&self) -> AudioBackend {
        self.backend
    }

    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.shared.channels
    }

    pub fn is_hardware_active(&self) -> bool {
        self.backend != AudioBackend::Silent && self.shared.stream_active.load(Ordering::Relaxed)
    }

    pub fn buffered_frames(&self) -> usize {
        self.shared.ring.available_read() / usize::from(self.shared.channels)
    }

    pub fn buffered_duration(&self) -> Duration {
        let frames = self.buffered_frames() as u64;
        let us = frames.saturating_mul(1_000_000) / u64::from(self.shared.sample_rate);
        Duration::from_micros(us)
    }

    pub fn push_samples(&self, samples: &[f32], pts_us: Option<i64>) -> usize {
        if let Some(pts) = pts_us
            && !self.shared.has_audio_pts.load(Ordering::Acquire)
        {
            self.shared.audio_base_pts_us.store(pts, Ordering::Release);
            self.shared.frames_played.store(0, Ordering::Release);
            self.shared
                .last_cb_mono_us
                .store(self.shared.mono_us(), Ordering::Release);
            self.shared.has_audio_pts.store(true, Ordering::Release);
        }
        if !self.is_hardware_active() {
            return samples.len();
        }
        self.shared.ring.push_interleaved(samples)
    }

    pub fn set_playing(&self, playing: bool) {
        let was_playing = self.shared.playing.swap(playing, Ordering::AcqRel);
        if playing && !was_playing {
            let now_mono = self.shared.mono_us();
            self.shared
                .wall_start_mono_us
                .store(now_mono, Ordering::Release);
            self.shared
                .last_cb_mono_us
                .store(now_mono, Ordering::Release);
            if let Some(stream) = &self.stream
                && stream.play().is_ok()
            {
                self.shared.stream_active.store(true, Ordering::Release);
            }
        } else if !playing && was_playing {
            let cur_pts = self.clock_us();
            self.shared
                .wall_base_pts_us
                .store(cur_pts, Ordering::Release);
            if let Some(stream) = &self.stream {
                let _ = stream.pause();
            }
        }
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    pub fn set_volume(&self, volume: f32) {
        let clamped = if volume.is_nan() {
            0.0
        } else {
            volume.clamp(0.0, 1.0)
        };
        self.shared
            .volume_bits
            .store(clamped.to_bits(), Ordering::Release);
        if clamped > 0.0 {
            self.shared.muted.store(false, Ordering::Release);
        }
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.shared.volume_bits.load(Ordering::Acquire))
    }

    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Release);
    }

    pub fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::Acquire)
    }

    pub fn mark_eos(&self) {
        self.shared.audio_eos.store(true, Ordering::Release);
    }

    pub fn reset_clock(&self, pts_us: i64) {
        let clamped = pts_us.max(0);
        if self.is_playing() && self.is_hardware_active() {
            self.shared.ring.clear();
        } else {
            self.shared.ring.force_reset_stopped();
        }
        self.shared.audio_eos.store(false, Ordering::Release);
        self.shared.has_audio_pts.store(false, Ordering::Release);
        self.shared.frames_played.store(0, Ordering::Release);
        self.shared
            .audio_base_pts_us
            .store(clamped, Ordering::Release);
        self.shared
            .wall_base_pts_us
            .store(clamped, Ordering::Release);
        let now_mono = self.shared.mono_us();
        self.shared
            .wall_start_mono_us
            .store(now_mono, Ordering::Release);
        self.shared
            .last_cb_mono_us
            .store(now_mono, Ordering::Release);
    }

    pub fn clock_us(&self) -> i64 {
        let playing = self.shared.playing.load(Ordering::Acquire);
        if !playing {
            return self.shared.wall_base_pts_us.load(Ordering::Acquire).max(0);
        }
        if self.is_hardware_active() && self.shared.has_audio_pts.load(Ordering::Acquire) {
            let frames = self.shared.frames_played.load(Ordering::Acquire);
            if frames > 0 {
                let base_pts = self.shared.audio_base_pts_us.load(Ordering::Acquire);
                let played_us =
                    (frames.saturating_mul(1_000_000) / u64::from(self.shared.sample_rate)) as i64;
                let last_cb = self.shared.last_cb_mono_us.load(Ordering::Acquire);
                let raw_since_cb = (self.shared.mono_us() - last_cb).max(0);
                let eos_drained = self.shared.audio_eos.load(Ordering::Acquire)
                    && self.shared.ring.available_read() == 0;
                let since_cb = if eos_drained {
                    raw_since_cb
                } else {
                    raw_since_cb.min(50_000)
                };
                let latency = self.shared.last_latency_us.load(Ordering::Acquire);
                let advance = (played_us + since_cb - latency).max(0);
                return (base_pts + advance).max(0);
            }
        }
        let base = self.shared.wall_base_pts_us.load(Ordering::Acquire);
        let start = self.shared.wall_start_mono_us.load(Ordering::Acquire);
        let elapsed = (self.shared.mono_us() - start).max(0);
        (base + elapsed).max(0)
    }

    pub fn stop(&self) {
        self.shared.playing.store(false, Ordering::Release);
        self.shared.stream_active.store(false, Ordering::Release);
        if let Some(stream) = &self.stream {
            let _ = stream.pause();
        }
        self.shared.ring.force_reset_stopped();
    }
}

impl Drop for AudioSink {
    fn drop(&mut self) {
        self.stop();
        self.stream.take();
    }
}

fn try_open_backend() -> Option<AudioSink> {
    #[cfg(target_os = "linux")]
    {
        if let Some(sink) = try_open_pipewire() {
            return Some(sink);
        }
        if !linux_has_audio_socket() {
            return None;
        }
    }
    try_open_host(&cpal::default_host(), AudioBackend::Cpal)
}

#[cfg(target_os = "linux")]
fn linux_has_audio_socket() -> bool {
    if std::env::var_os("PIPEWIRE_REMOTE").is_some() {
        return true;
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        let base = std::path::PathBuf::from(dir);
        if base.join("pipewire-0").exists() || base.join("pulse").join("native").exists() {
            return true;
        }
        return false;
    }
    false
}

#[cfg(target_os = "linux")]
fn try_open_pipewire() -> Option<AudioSink> {
    if !cpal::available_hosts().contains(&cpal::HostId::PipeWire) {
        return None;
    }
    let host = cpal::host_from_id(cpal::HostId::PipeWire).ok()?;
    try_open_host(&host, AudioBackend::PipeWire)
}

fn try_open_host(host: &cpal::Host, backend: AudioBackend) -> Option<AudioSink> {
    let device = host.default_output_device()?;
    let preferred = StreamConfig {
        channels: AUDIO_CHANNELS,
        sample_rate: AUDIO_SAMPLE_RATE,
        buffer_size: BufferSize::Default,
    };

    let config = match device.default_output_config() {
        Ok(def) => {
            if backend == AudioBackend::PipeWire {
                preferred
            } else {
                let mut cfg: StreamConfig = def.into();
                if cfg.channels == 0 {
                    cfg.channels = AUDIO_CHANNELS;
                }
                if cfg.sample_rate == 0 {
                    cfg.sample_rate = AUDIO_SAMPLE_RATE;
                }
                cfg
            }
        }
        Err(_) => preferred,
    };

    let shared = Arc::new(SharedAudioState::new(config.sample_rate, config.channels));
    let cb_shared = Arc::clone(&shared);
    let err_shared = Arc::clone(&shared);

    let channels = usize::from(config.channels.max(1));
    let ramp_step = 1.0f32 / (config.sample_rate.max(8_000) as f32 * 0.005);
    let mut current_gain = 0.0f32;

    let stream = device
        .build_output_stream(
            config,
            move |output: &mut [f32], info: &OutputCallbackInfo| {
                let playing = cb_shared.playing.load(Ordering::Acquire);
                let target_gain = cb_shared.target_gain();
                let frames_needed = output.len() / channels;

                if !playing {
                    for frame in output.chunks_exact_mut(channels) {
                        current_gain = slew_gain(current_gain, 0.0, ramp_step);
                        for sample in frame {
                            *sample = 0.0;
                        }
                    }
                    return;
                }

                let popped = cb_shared.ring.pop_interleaved(output);
                let popped_frames = popped / channels;
                for sample in &mut output[popped..] {
                    *sample = 0.0;
                }

                for frame in output.chunks_exact_mut(channels) {
                    current_gain = slew_gain(current_gain, target_gain, ramp_step);
                    for sample in frame {
                        *sample *= current_gain;
                    }
                }

                if popped_frames > 0 {
                    cb_shared
                        .frames_played
                        .fetch_add(popped_frames as u64, Ordering::Release);
                    let ts = info.timestamp();
                    let latency_us = (ts.playback.duration_since(ts.callback).as_micros() as i64)
                        .clamp(0, 500_000);
                    cb_shared
                        .last_latency_us
                        .store(latency_us, Ordering::Release);
                    cb_shared
                        .last_cb_mono_us
                        .store(cb_shared.mono_us(), Ordering::Release);
                } else if frames_needed > 0 {
                    cb_shared
                        .last_cb_mono_us
                        .store(cb_shared.mono_us(), Ordering::Release);
                }
            },
            move |_err| {
                err_shared.stream_active.store(false, Ordering::Release);
            },
            None,
        )
        .ok()?;

    let _ = stream.pause();
    shared.stream_active.store(true, Ordering::Release);
    Some(AudioSink {
        shared,
        stream: Some(stream),
        backend,
    })
}

#[inline]
fn slew_gain(current: f32, target: f32, max_step: f32) -> f32 {
    let diff = target - current;
    if diff.abs() <= max_step {
        target
    } else if diff > 0.0 {
        current + max_step
    } else {
        current - max_step
    }
}
