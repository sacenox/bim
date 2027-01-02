use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_int, c_void};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ffmpeg_next::ffi;

use crate::audio::{AudioBackend, AudioSink};
use crate::{MediaError, Result};

static FFMPEG_INIT: OnceLock<std::result::Result<(), String>> = OnceLock::new();

fn ensure_ffmpeg_init() -> Result<()> {
    let res = FFMPEG_INIT.get_or_init(|| {
        ffmpeg_next::init().map_err(|err| err.to_string())?;
        ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Quiet);
        Ok(())
    });
    res.clone().map_err(MediaError::VideoDecode)
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvFormat {
    Nv12 = 0,
    Yuv420p = 1,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvColorSpace {
    Bt601 = 0,
    Bt709 = 1,
    Bt2020 = 2,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvColorRange {
    Limited = 0,
    Full = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwAccel {
    None,
    VaApi,
    VideoToolbox,
    D3d11va,
}

impl HwAccel {
    pub const fn is_hardware(self) -> bool {
        !matches!(self, Self::None)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "SW",
            Self::VaApi => "VA-API",
            Self::VideoToolbox => "VideoToolbox",
            Self::D3d11va => "D3D11VA",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub duration_ms: i64,
    pub fps: f64,
    pub fps_num: u32,
    pub fps_den: u32,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub has_audio: bool,
    pub hw_accel: HwAccel,
    pub audio_backend: AudioBackend,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoOpenOptions {
    pub allow_hw_accel: bool,
    pub enable_audio: bool,
}

impl Default for VideoOpenOptions {
    fn default() -> Self {
        Self {
            allow_hw_accel: true,
            enable_audio: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct YuvFrame {
    pub width: u32,
    pub height: u32,
    pub format: YuvFormat,
    pub color_space: YuvColorSpace,
    pub color_range: YuvColorRange,
    pub y_plane: Vec<u8>,
    pub y_stride: u32,
    pub u_plane: Vec<u8>,
    pub u_stride: u32,
    pub v_plane: Vec<u8>,
    pub v_stride: u32,
    pub pts_ms: i64,
    pub seq: u64,
}

impl YuvFrame {
    fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            format: YuvFormat::Yuv420p,
            color_space: YuvColorSpace::Bt709,
            color_range: YuvColorRange::Limited,
            y_plane: Vec::new(),
            y_stride: 0,
            u_plane: Vec::new(),
            u_stride: 0,
            v_plane: Vec::new(),
            v_stride: 0,
            pts_ms: 0,
            seq: 0,
        }
    }

    pub fn y_slice(&self) -> &[u8] {
        &self.y_plane
    }

    pub fn u_slice(&self) -> &[u8] {
        &self.u_plane
    }

    pub fn v_slice(&self) -> &[u8] {
        &self.v_plane
    }

    pub fn to_rgba8(&self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return Vec::new();
        }
        let mut out = vec![0u8; w * h * 4];
        let y_stride = self.y_stride as usize;
        let u_stride = self.u_stride as usize;
        let v_stride = self.v_stride as usize;

        for row in 0..h {
            let y_row = row * y_stride;
            let c_row = row / 2;
            for col in 0..w {
                let y_raw = f32::from(self.y_plane[y_row + col]) / 255.0;
                let (u_raw, v_raw) = match self.format {
                    YuvFormat::Nv12 => {
                        let off = c_row * u_stride + (col / 2) * 2;
                        (
                            f32::from(self.u_plane[off]) / 255.0,
                            f32::from(self.u_plane[off + 1]) / 255.0,
                        )
                    }
                    YuvFormat::Yuv420p => {
                        let u_off = c_row * u_stride + (col / 2);
                        let v_off = c_row * v_stride + (col / 2);
                        (
                            f32::from(self.u_plane[u_off]) / 255.0,
                            f32::from(self.v_plane[v_off]) / 255.0,
                        )
                    }
                };

                let (y, cb, cr) = match self.color_range {
                    YuvColorRange::Limited => (
                        (y_raw - 16.0 / 255.0) * (255.0 / 219.0),
                        (u_raw - 128.0 / 255.0) * (255.0 / 224.0),
                        (v_raw - 128.0 / 255.0) * (255.0 / 224.0),
                    ),
                    YuvColorRange::Full => (y_raw, u_raw - 128.0 / 255.0, v_raw - 128.0 / 255.0),
                };

                let (r, g, b) = match self.color_space {
                    YuvColorSpace::Bt601 => (
                        y + 1.402 * cr,
                        y - 0.344_136_3 * cb - 0.714_136_3 * cr,
                        y + 1.772 * cb,
                    ),
                    YuvColorSpace::Bt709 => (
                        y + 1.5748 * cr,
                        y - 0.187_324_27 * cb - 0.468_124_27 * cr,
                        y + 1.8556 * cb,
                    ),
                    YuvColorSpace::Bt2020 => (
                        y + 1.4746 * cr,
                        y - 0.164_553_13 * cb - 0.571_353_13 * cr,
                        y + 1.8814 * cb,
                    ),
                };

                let dst = (row * w + col) * 4;
                out[dst] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
                out[dst + 1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
                out[dst + 2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
                out[dst + 3] = 255;
            }
        }
        out
    }
}

struct DoubleBuffer {
    front: YuvFrame,
    back: YuvFrame,
    has_frame: bool,
}

impl DoubleBuffer {
    fn new() -> Self {
        Self {
            front: YuvFrame::empty(),
            back: YuvFrame::empty(),
            has_frame: false,
        }
    }
}

enum PendingCommand {
    Seek { target_ms: i64, seq: u64 },
    Step { delta: i32, seq: u64 },
}

struct ControlState {
    pending: Option<PendingCommand>,
    completed_seq: u64,
    shutdown: bool,
}

struct SharedVideoState {
    frames: Mutex<DoubleBuffer>,
    frame_seq: AtomicU64,
    ctrl: Mutex<ControlState>,
    wake: Condvar,
    cmd_done: Condvar,
    next_cmd_seq: AtomicU64,
    playing: AtomicBool,
    looping: AtomicBool,
    eof: AtomicBool,
    position_ms: AtomicI64,
    duration_ms: AtomicI64,
    audio: AudioSink,
}

pub struct VideoPlayer {
    info: VideoInfo,
    shared: Arc<SharedVideoState>,
    last_polled_seq: AtomicU64,
    worker: Option<JoinHandle<()>>,
}

impl VideoPlayer {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_options(path, VideoOpenOptions::default())
    }

    pub fn open_with_options(path: impl AsRef<Path>, opts: VideoOpenOptions) -> Result<Self> {
        ensure_ffmpeg_init()?;
        let path = path.as_ref();
        if !path.exists() {
            return Err(MediaError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("video file not found: {}", path.display()),
            )));
        }

        let mut engine = DecodeEngine::open(path, opts)?;
        let audio_sink = AudioSink::open(opts.enable_audio && engine.has_audio());
        let audio_backend = audio_sink.backend();
        engine.configure_audio_target(audio_sink.sample_rate(), audio_sink.channels());

        let shared = Arc::new(SharedVideoState {
            frames: Mutex::new(DoubleBuffer::new()),
            frame_seq: AtomicU64::new(0),
            ctrl: Mutex::new(ControlState {
                pending: None,
                completed_seq: 0,
                shutdown: false,
            }),
            wake: Condvar::new(),
            cmd_done: Condvar::new(),
            next_cmd_seq: AtomicU64::new(1),
            playing: AtomicBool::new(false),
            looping: AtomicBool::new(false),
            eof: AtomicBool::new(false),
            position_ms: AtomicI64::new(0),
            duration_ms: AtomicI64::new(engine.duration_ms),
            audio: audio_sink,
        });

        let mut recycle = YuvFrame::empty();
        let first_frame = engine.decode_initial_frame(&mut recycle)?;
        let initial_pts_us = first_frame.pts_us;
        publish_frame(&shared, first_frame.frame, &mut recycle);
        shared
            .position_ms
            .store(initial_pts_us / 1000, Ordering::Release);
        shared.audio.reset_clock(initial_pts_us);

        let info = VideoInfo {
            width: engine.width,
            height: engine.height,
            duration_ms: engine.duration_ms,
            fps: engine.fps,
            fps_num: engine.fps_num,
            fps_den: engine.fps_den,
            video_codec: engine.video_codec.clone(),
            audio_codec: engine.audio_codec.clone(),
            has_audio: engine.has_audio(),
            hw_accel: engine.hw_accel,
            audio_backend,
        };

        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("rim-video-decode".to_string())
            .spawn(move || decode_thread_main(engine, worker_shared, recycle))
            .map_err(MediaError::Io)?;

        Ok(Self {
            info,
            shared,
            last_polled_seq: AtomicU64::new(0),
            worker: Some(worker),
        })
    }

    pub fn info(&self) -> VideoInfo {
        self.info.clone()
    }

    pub fn play(&self) {
        if self.shared.eof.load(Ordering::Acquire) {
            self.seek_ms(0);
        }
        let pos_us = self.shared.position_ms.load(Ordering::Acquire).max(0) * 1000;
        if !self.shared.playing.swap(true, Ordering::AcqRel) {
            self.shared.audio.reset_clock(pos_us);
            self.shared.audio.set_playing(true);
            self.shared.wake.notify_all();
        }
    }

    pub fn pause(&self) {
        if self.shared.playing.swap(false, Ordering::AcqRel) {
            self.shared.audio.set_playing(false);
            let pos = (self.shared.audio.clock_us() / 1000).max(0);
            self.shared.position_ms.store(pos, Ordering::Release);
            self.shared.wake.notify_all();
        }
    }

    pub fn toggle_play(&self) {
        if self.is_playing() {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    pub fn seek_ms(&self, pos_ms: i64) {
        let dur = self.shared.duration_ms.load(Ordering::Acquire);
        let clamped = if dur > 0 {
            pos_ms.clamp(0, dur)
        } else {
            pos_ms.max(0)
        };
        let seq = self.shared.next_cmd_seq.fetch_add(1, Ordering::AcqRel);
        let mut ctrl = self.shared.ctrl.lock().unwrap_or_else(|e| e.into_inner());
        if ctrl.shutdown {
            return;
        }
        ctrl.pending = Some(PendingCommand::Seek {
            target_ms: clamped,
            seq,
        });
        self.shared.wake.notify_all();
        while !ctrl.shutdown && ctrl.completed_seq < seq {
            ctrl = self
                .shared
                .cmd_done
                .wait(ctrl)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn seek_relative_ms(&self, delta_ms: i64) {
        let current = self.position_ms();
        self.seek_ms(current.saturating_add(delta_ms));
    }

    pub fn step_frame(&self, delta: i32) {
        if delta == 0 {
            return;
        }
        self.pause();
        let seq = self.shared.next_cmd_seq.fetch_add(1, Ordering::AcqRel);
        let mut ctrl = self.shared.ctrl.lock().unwrap_or_else(|e| e.into_inner());
        if ctrl.shutdown {
            return;
        }
        ctrl.pending = Some(PendingCommand::Step { delta, seq });
        self.shared.wake.notify_all();
        while !ctrl.shutdown && ctrl.completed_seq < seq {
            ctrl = self
                .shared
                .cmd_done
                .wait(ctrl)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared.audio.set_volume(volume);
    }

    pub fn volume(&self) -> f32 {
        self.shared.audio.volume()
    }

    pub fn set_muted(&self, muted: bool) {
        self.shared.audio.set_muted(muted);
    }

    pub fn is_muted(&self) -> bool {
        self.shared.audio.is_muted()
    }

    pub fn set_loop(&self, looping: bool) {
        self.shared.looping.store(looping, Ordering::Release);
    }

    pub fn is_looping(&self) -> bool {
        self.shared.looping.load(Ordering::Acquire)
    }

    pub fn position_ms(&self) -> i64 {
        if self.is_playing() {
            let clk_ms = (self.shared.audio.clock_us() / 1000).max(0);
            let dur = self.shared.duration_ms.load(Ordering::Acquire);
            if dur > 0 { clk_ms.min(dur) } else { clk_ms }
        } else {
            self.shared.position_ms.load(Ordering::Acquire).max(0)
        }
    }

    pub fn duration_ms(&self) -> i64 {
        self.shared.duration_ms.load(Ordering::Acquire)
    }

    pub fn is_eof(&self) -> bool {
        self.shared.eof.load(Ordering::Acquire)
    }

    pub fn has_new_frame(&self) -> bool {
        let cur = self.shared.frame_seq.load(Ordering::Acquire);
        cur > self.last_polled_seq.load(Ordering::Acquire)
    }

    pub fn with_current_frame<R>(&self, f: impl FnOnce(&YuvFrame) -> R) -> Option<R> {
        let guard = self.shared.frames.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.has_frame {
            return None;
        }
        Some(f(&guard.front))
    }

    pub fn poll_frame<R>(&self, f: impl FnOnce(&YuvFrame) -> R) -> Option<R> {
        let cur = self.shared.frame_seq.load(Ordering::Acquire);
        let prev = self.last_polled_seq.load(Ordering::Acquire);
        if cur <= prev {
            return None;
        }
        let guard = self.shared.frames.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.has_frame {
            return None;
        }
        self.last_polled_seq
            .store(guard.front.seq, Ordering::Release);
        Some(f(&guard.front))
    }

    pub fn current_frame(&self) -> Option<YuvFrame> {
        self.with_current_frame(Clone::clone)
    }

    pub fn copy_current_frame_rgba(&self) -> Option<Vec<u8>> {
        self.with_current_frame(YuvFrame::to_rgba8)
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.shared.playing.store(false, Ordering::Release);
        self.shared.audio.stop();
        {
            let mut ctrl = self.shared.ctrl.lock().unwrap_or_else(|e| e.into_inner());
            ctrl.shutdown = true;
            self.shared.wake.notify_all();
            self.shared.cmd_done.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct DecodedYuv {
    frame: YuvFrame,
    pts_us: i64,
}

fn publish_frame(shared: &SharedVideoState, mut frame: YuvFrame, recycle: &mut YuvFrame) {
    let seq = shared.frame_seq.fetch_add(1, Ordering::AcqRel) + 1;
    frame.seq = seq;
    let mut guard = shared.frames.lock().unwrap_or_else(|e| e.into_inner());
    guard.back = frame;
    let DoubleBuffer {
        front,
        back,
        has_frame,
    } = &mut *guard;
    std::mem::swap(front, back);
    *has_frame = true;
    std::mem::swap(back, recycle);
}

fn decode_thread_main(
    mut engine: DecodeEngine,
    shared: Arc<SharedVideoState>,
    mut recycle: YuvFrame,
) {
    let mut queued_videos: VecDeque<DecodedYuv> = VecDeque::new();
    let mut pending_audio: VecDeque<f32> = VecDeque::new();
    let mut pending_audio_pts: Option<i64> = None;
    let mut demux_eof = false;
    let mut decoder_eof = false;
    let mut last_pts_us: i64 = shared.position_ms.load(Ordering::Acquire) * 1000;
    let mut audio_floor_us: i64 = last_pts_us;

    loop {
        let cmd = {
            let mut ctrl = shared.ctrl.lock().unwrap_or_else(|e| e.into_inner());
            if ctrl.shutdown {
                break;
            }
            if let Some(c) = ctrl.pending.take() {
                Some(c)
            } else if !shared.playing.load(Ordering::Acquire) {
                while !ctrl.shutdown
                    && ctrl.pending.is_none()
                    && !shared.playing.load(Ordering::Acquire)
                {
                    ctrl = shared.wake.wait(ctrl).unwrap_or_else(|e| e.into_inner());
                }
                if ctrl.shutdown {
                    break;
                }
                ctrl.pending.take()
            } else {
                None
            }
        };

        if let Some(cmd) = cmd {
            match cmd {
                PendingCommand::Seek { target_ms, seq } => {
                    let was_playing = shared.playing.load(Ordering::Acquire);
                    if let Some(old) = queued_videos.pop_back() {
                        recycle = old.frame;
                    }
                    queued_videos.clear();
                    pending_audio.clear();
                    pending_audio_pts = None;
                    demux_eof = false;
                    decoder_eof = false;
                    shared.eof.store(false, Ordering::Release);
                    let target_us = target_ms.max(0) * 1000;
                    if let Ok(Some(decoded)) = engine.seek_to_us(target_us, &mut recycle) {
                        last_pts_us = decoded.pts_us;
                        audio_floor_us = decoded.pts_us;
                        publish_frame(&shared, decoded.frame, &mut recycle);
                        shared
                            .position_ms
                            .store(decoded.pts_us / 1000, Ordering::Release);
                        shared.audio.reset_clock(decoded.pts_us);
                        if was_playing {
                            shared.audio.set_playing(true);
                        }
                    } else {
                        audio_floor_us = target_us;
                        shared.position_ms.store(target_ms, Ordering::Release);
                        shared.audio.reset_clock(target_us);
                    }
                    let mut ctrl = shared.ctrl.lock().unwrap_or_else(|e| e.into_inner());
                    ctrl.completed_seq = ctrl.completed_seq.max(seq);
                    shared.cmd_done.notify_all();
                    continue;
                }
                PendingCommand::Step { delta, seq } => {
                    if let Some(old) = queued_videos.pop_back() {
                        recycle = old.frame;
                    }
                    queued_videos.clear();
                    pending_audio.clear();
                    pending_audio_pts = None;
                    if delta > 0 {
                        let mut stepped: Option<DecodedYuv> = None;
                        for _ in 0..delta {
                            match engine.decode_next_video_only(&mut demux_eof, &mut recycle) {
                                Ok(Some(frame)) => {
                                    if let Some(prev) = stepped.replace(frame) {
                                        recycle = prev.frame;
                                    }
                                }
                                Ok(None) => {
                                    decoder_eof = true;
                                    shared.eof.store(true, Ordering::Release);
                                    break;
                                }
                                Err(_) => break,
                            }
                        }
                        if let Some(decoded) = stepped {
                            last_pts_us = decoded.pts_us;
                            audio_floor_us = decoded.pts_us;
                            shared.eof.store(false, Ordering::Release);
                            publish_frame(&shared, decoded.frame, &mut recycle);
                            shared
                                .position_ms
                                .store(decoded.pts_us / 1000, Ordering::Release);
                            shared.audio.reset_clock(decoded.pts_us);
                        }
                    } else {
                        demux_eof = false;
                        decoder_eof = false;
                        shared.eof.store(false, Ordering::Release);
                        let frame_dur_us = (1_000_000.0 / engine.fps.max(1.0)).round() as i64;
                        let target_us = (last_pts_us + i64::from(delta) * frame_dur_us).max(0);
                        if let Ok(Some(decoded)) =
                            engine.step_backward_to_us(target_us, last_pts_us, &mut recycle)
                        {
                            last_pts_us = decoded.pts_us;
                            audio_floor_us = decoded.pts_us;
                            publish_frame(&shared, decoded.frame, &mut recycle);
                            shared
                                .position_ms
                                .store(decoded.pts_us / 1000, Ordering::Release);
                            shared.audio.reset_clock(decoded.pts_us);
                        }
                    }
                    let mut ctrl = shared.ctrl.lock().unwrap_or_else(|e| e.into_inner());
                    ctrl.completed_seq = ctrl.completed_seq.max(seq);
                    shared.cmd_done.notify_all();
                    continue;
                }
            }
        }

        if !shared.playing.load(Ordering::Acquire) {
            continue;
        }

        drain_pending_audio(&shared.audio, &mut pending_audio, &mut pending_audio_pts);

        let need_audio_refill = engine.has_audio()
            && shared.audio.is_hardware_active()
            && pending_audio.is_empty()
            && shared.audio.buffered_duration() < Duration::from_millis(200)
            && queued_videos.len() < 16;

        if !decoder_eof && (queued_videos.is_empty() || need_audio_refill) {
            match engine.pump_next_frame(
                &shared.audio,
                &mut pending_audio,
                &mut pending_audio_pts,
                audio_floor_us,
                &mut demux_eof,
                &mut recycle,
            ) {
                Ok(Some(decoded)) => {
                    queued_videos.push_back(decoded);
                }
                Ok(None) => {
                    decoder_eof = true;
                    shared.audio.mark_eos();
                }
                Err(_) => {
                    decoder_eof = true;
                    shared.audio.mark_eos();
                }
            }
            let front_due = queued_videos
                .front()
                .is_some_and(|f| f.pts_us - shared.audio.clock_us() <= 2_000);
            if need_audio_refill && !decoder_eof && queued_videos.len() < 16 && !front_due {
                continue;
            }
        }

        if let Some(decoded) = queued_videos.front() {
            let clock_us = shared.audio.clock_us();
            let diff_us = decoded.pts_us - clock_us;
            if diff_us <= 2_000 {
                let decoded = queued_videos.pop_front().unwrap();
                last_pts_us = decoded.pts_us;
                shared
                    .position_ms
                    .store(decoded.pts_us / 1000, Ordering::Release);
                publish_frame(&shared, decoded.frame, &mut recycle);
            } else {
                let wait_us = diff_us.min(12_000) as u64;
                let ctrl = shared.ctrl.lock().unwrap_or_else(|e| e.into_inner());
                if !ctrl.shutdown
                    && ctrl.pending.is_none()
                    && shared.playing.load(Ordering::Acquire)
                {
                    let _ = shared
                        .wake
                        .wait_timeout(ctrl, Duration::from_micros(wait_us));
                }
            }
            continue;
        }

        if decoder_eof {
            if shared.looping.load(Ordering::Acquire) {
                queued_videos.clear();
                pending_audio.clear();
                pending_audio_pts = None;
                demux_eof = false;
                decoder_eof = false;
                shared.eof.store(false, Ordering::Release);
                if let Ok(Some(decoded)) = engine.seek_to_us(0, &mut recycle) {
                    last_pts_us = decoded.pts_us;
                    audio_floor_us = decoded.pts_us;
                    publish_frame(&shared, decoded.frame, &mut recycle);
                    shared
                        .position_ms
                        .store(decoded.pts_us / 1000, Ordering::Release);
                    shared.audio.reset_clock(decoded.pts_us);
                    shared.audio.set_playing(true);
                }
            } else {
                shared.eof.store(true, Ordering::Release);
                shared.playing.store(false, Ordering::Release);
                shared.audio.set_playing(false);
                let dur = shared.duration_ms.load(Ordering::Acquire);
                let final_pos = dur.max(last_pts_us / 1000);
                shared.position_ms.store(final_pos, Ordering::Release);
            }
        }
    }
}

fn drain_pending_audio(
    sink: &AudioSink,
    pending: &mut VecDeque<f32>,
    pending_pts: &mut Option<i64>,
) {
    if pending.is_empty() {
        return;
    }
    let slice = pending.make_contiguous();
    let pushed = sink.push_samples(slice, *pending_pts);
    if pushed > 0 {
        *pending_pts = None;
        pending.drain(..pushed);
    }
}

struct DecodeEngine {
    fmt_ctx: *mut ffi::AVFormatContext,
    video_stream_idx: c_int,
    video_ctx: *mut ffi::AVCodecContext,
    video_hw_ctx: *mut ffi::AVBufferRef,
    video_hw_pix_fmt: ffi::AVPixelFormat,
    video_opaque_fmt: *mut ffi::AVPixelFormat,
    video_time_base: ffi::AVRational,
    audio_stream_idx: c_int,
    audio_ctx: *mut ffi::AVCodecContext,
    audio_time_base: ffi::AVRational,
    swr_ctx: *mut ffi::SwrContext,
    swr_in_rate: c_int,
    swr_in_fmt: ffi::AVSampleFormat,
    swr_in_channels: c_int,
    audio_out_rate: c_int,
    audio_out_channels: c_int,
    sws_ctx: *mut ffi::SwsContext,
    sws_src_fmt: ffi::AVPixelFormat,
    sws_w: c_int,
    sws_h: c_int,
    sws_dst_frame: *mut ffi::AVFrame,
    raw_frame: *mut ffi::AVFrame,
    sw_frame: *mut ffi::AVFrame,
    audio_frame: *mut ffi::AVFrame,
    packet: *mut ffi::AVPacket,
    audio_scratch: Vec<f32>,
    width: u32,
    height: u32,
    duration_ms: i64,
    fps: f64,
    fps_num: u32,
    fps_den: u32,
    video_codec: String,
    audio_codec: Option<String>,
    hw_accel: HwAccel,
    allow_hw_accel: bool,
    fallback_color_space: YuvColorSpace,
    fallback_color_range: YuvColorRange,
}

unsafe impl Send for DecodeEngine {}

impl DecodeEngine {
    fn open(path: &Path, opts: VideoOpenOptions) -> Result<Self> {
        let c_path = path_to_cstring(path)?;
        let mut fmt_ctx: *mut ffi::AVFormatContext = ptr::null_mut();

        unsafe {
            let ret = ffi::avformat_open_input(
                &mut fmt_ctx,
                c_path.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
            );
            if ret < 0 || fmt_ctx.is_null() {
                return Err(MediaError::VideoOpen(ffmpeg_err_string(ret)));
            }

            let ret = ffi::avformat_find_stream_info(fmt_ctx, ptr::null_mut());
            if ret < 0 {
                ffi::avformat_close_input(&mut fmt_ctx);
                return Err(MediaError::VideoOpen(ffmpeg_err_string(ret)));
            }

            let video_stream_idx = ffi::av_find_best_stream(
                fmt_ctx,
                ffi::AVMediaType::AVMEDIA_TYPE_VIDEO,
                -1,
                -1,
                ptr::null_mut(),
                0,
            );
            if video_stream_idx < 0 {
                ffi::avformat_close_input(&mut fmt_ctx);
                return Err(MediaError::NoVideoStream);
            }

            let v_stream = *(*fmt_ctx).streams.add(video_stream_idx as usize);
            let v_par = (*v_stream).codecpar;
            let width = (*v_par).width.max(0) as u32;
            let height = (*v_par).height.max(0) as u32;
            let video_time_base = (*v_stream).time_base;

            let (fps, fps_num, fps_den) = extract_fps(v_stream);
            let duration_ms = extract_duration_ms(fmt_ctx, v_stream);
            let fallback_color_space = map_color_space((*v_par).color_space, width, height);
            let fallback_color_range = map_color_range(
                (*v_par).color_range,
                std::mem::transmute::<c_int, ffi::AVPixelFormat>((*v_par).format),
            );

            let (
                video_ctx,
                video_hw_ctx,
                video_hw_pix_fmt,
                video_opaque_fmt,
                hw_accel,
                video_codec,
            ) = match open_video_decoder(v_par, opts.allow_hw_accel) {
                Ok(opened) => opened,
                Err(err) => {
                    ffi::avformat_close_input(&mut fmt_ctx);
                    return Err(err);
                }
            };

            let mut audio_stream_idx = -1;
            let mut audio_ctx = ptr::null_mut();
            let mut audio_time_base = ffi::AVRational { num: 1, den: 1 };
            let mut audio_codec = None;

            if opts.enable_audio {
                let a_idx = ffi::av_find_best_stream(
                    fmt_ctx,
                    ffi::AVMediaType::AVMEDIA_TYPE_AUDIO,
                    -1,
                    video_stream_idx,
                    ptr::null_mut(),
                    0,
                );
                if a_idx >= 0 {
                    let a_stream = *(*fmt_ctx).streams.add(a_idx as usize);
                    if let Ok((ctx, name)) = open_audio_decoder((*a_stream).codecpar) {
                        audio_stream_idx = a_idx;
                        audio_ctx = ctx;
                        audio_time_base = (*a_stream).time_base;
                        audio_codec = Some(name);
                    }
                }
            }

            let raw_frame = ffi::av_frame_alloc();
            let sw_frame = ffi::av_frame_alloc();
            let audio_frame = ffi::av_frame_alloc();
            let packet = ffi::av_packet_alloc();
            if raw_frame.is_null()
                || sw_frame.is_null()
                || audio_frame.is_null()
                || packet.is_null()
            {
                if !raw_frame.is_null() {
                    let mut p = raw_frame;
                    ffi::av_frame_free(&mut p);
                }
                if !sw_frame.is_null() {
                    let mut p = sw_frame;
                    ffi::av_frame_free(&mut p);
                }
                if !audio_frame.is_null() {
                    let mut p = audio_frame;
                    ffi::av_frame_free(&mut p);
                }
                if !packet.is_null() {
                    let mut p = packet;
                    ffi::av_packet_free(&mut p);
                }
                free_video_decoder(video_ctx, video_hw_ctx, video_opaque_fmt);
                if !audio_ctx.is_null() {
                    let mut ac = audio_ctx;
                    ffi::avcodec_free_context(&mut ac);
                }
                ffi::avformat_close_input(&mut fmt_ctx);
                return Err(MediaError::VideoOpen(
                    "failed to allocate FFmpeg frames".to_string(),
                ));
            }

            Ok(Self {
                fmt_ctx,
                video_stream_idx,
                video_ctx,
                video_hw_ctx,
                video_hw_pix_fmt,
                video_opaque_fmt,
                video_time_base,
                audio_stream_idx,
                audio_ctx,
                audio_time_base,
                swr_ctx: ptr::null_mut(),
                swr_in_rate: 0,
                swr_in_fmt: ffi::AVSampleFormat::AV_SAMPLE_FMT_NONE,
                swr_in_channels: 0,
                audio_out_rate: 48_000,
                audio_out_channels: 2,
                sws_ctx: ptr::null_mut(),
                sws_src_fmt: ffi::AVPixelFormat::AV_PIX_FMT_NONE,
                sws_w: 0,
                sws_h: 0,
                sws_dst_frame: ptr::null_mut(),
                raw_frame,
                sw_frame,
                audio_frame,
                packet,
                audio_scratch: Vec::new(),
                width,
                height,
                duration_ms,
                fps,
                fps_num,
                fps_den,
                video_codec,
                audio_codec,
                hw_accel,
                allow_hw_accel: opts.allow_hw_accel,
                fallback_color_space,
                fallback_color_range,
            })
        }
    }

    fn has_audio(&self) -> bool {
        self.audio_stream_idx >= 0 && !self.audio_ctx.is_null()
    }

    fn configure_audio_target(&mut self, sample_rate: u32, channels: u16) {
        self.audio_out_rate = sample_rate.max(8_000) as c_int;
        self.audio_out_channels = channels.max(1) as c_int;
    }

    fn decode_initial_frame(&mut self, recycle: &mut YuvFrame) -> Result<DecodedYuv> {
        let mut demux_eof = false;
        match self.decode_next_video_only(&mut demux_eof, recycle) {
            Ok(Some(frame)) => {
                if self.width == 0 || self.height == 0 {
                    self.width = frame.frame.width;
                    self.height = frame.frame.height;
                }
                return Ok(frame);
            }
            Ok(None) | Err(_) if self.hw_accel.is_hardware() => {}
            Ok(None) => {
                return Err(MediaError::VideoDecode(
                    "video stream produced zero frames".to_string(),
                ));
            }
            Err(err) => return Err(err),
        }

        self.reopen_video_software()?;
        let mut demux_eof = false;
        match self.decode_next_video_only(&mut demux_eof, recycle)? {
            Some(frame) => {
                if self.width == 0 || self.height == 0 {
                    self.width = frame.frame.width;
                    self.height = frame.frame.height;
                }
                Ok(frame)
            }
            None => Err(MediaError::VideoDecode(
                "video stream produced zero frames".to_string(),
            )),
        }
    }

    fn reopen_video_software(&mut self) -> Result<()> {
        unsafe {
            free_video_decoder(self.video_ctx, self.video_hw_ctx, self.video_opaque_fmt);
            self.video_ctx = ptr::null_mut();
            self.video_hw_ctx = ptr::null_mut();
            self.video_opaque_fmt = ptr::null_mut();
            self.video_hw_pix_fmt = ffi::AVPixelFormat::AV_PIX_FMT_NONE;
            self.hw_accel = HwAccel::None;
            self.allow_hw_accel = false;

            let _ = ffi::av_seek_frame(self.fmt_ctx, -1, 0, ffi::AVSEEK_FLAG_BACKWARD);
            if !self.audio_ctx.is_null() {
                ffi::avcodec_flush_buffers(self.audio_ctx);
            }

            let v_stream = *(*self.fmt_ctx).streams.add(self.video_stream_idx as usize);
            let (ctx, hw_ctx, hw_fmt, opaque, accel, codec) =
                open_video_decoder((*v_stream).codecpar, false)?;
            self.video_ctx = ctx;
            self.video_hw_ctx = hw_ctx;
            self.video_hw_pix_fmt = hw_fmt;
            self.video_opaque_fmt = opaque;
            self.hw_accel = accel;
            self.video_codec = codec;
        }
        Ok(())
    }

    fn decode_next_video_only(
        &mut self,
        demux_eof: &mut bool,
        recycle: &mut YuvFrame,
    ) -> Result<Option<DecodedYuv>> {
        loop {
            if let Some(frame) = self.receive_video_frame(recycle)? {
                return Ok(Some(frame));
            }
            if *demux_eof {
                return Ok(None);
            }
            unsafe {
                let ret = ffi::av_read_frame(self.fmt_ctx, self.packet);
                if ret == ffi::AVERROR_EOF {
                    *demux_eof = true;
                    let _ = ffi::avcodec_send_packet(self.video_ctx, ptr::null());
                    continue;
                }
                if ret < 0 {
                    return Err(MediaError::VideoDecode(ffmpeg_err_string(ret)));
                }
                let stream_idx = (*self.packet).stream_index;
                if stream_idx == self.video_stream_idx {
                    let send_ret = ffi::avcodec_send_packet(self.video_ctx, self.packet);
                    ffi::av_packet_unref(self.packet);
                    if send_ret < 0 && send_ret != ffi::AVERROR(ffi::EAGAIN) {
                        return Err(MediaError::VideoDecode(ffmpeg_err_string(send_ret)));
                    }
                } else {
                    ffi::av_packet_unref(self.packet);
                }
            }
        }
    }

    fn pump_next_frame(
        &mut self,
        audio_sink: &AudioSink,
        pending_audio: &mut VecDeque<f32>,
        pending_audio_pts: &mut Option<i64>,
        audio_floor_us: i64,
        demux_eof: &mut bool,
        recycle: &mut YuvFrame,
    ) -> Result<Option<DecodedYuv>> {
        loop {
            if let Some(frame) = self.receive_video_frame(recycle)? {
                return Ok(Some(frame));
            }
            if *demux_eof {
                return Ok(None);
            }
            unsafe {
                let ret = ffi::av_read_frame(self.fmt_ctx, self.packet);
                if ret == ffi::AVERROR_EOF {
                    *demux_eof = true;
                    let _ = ffi::avcodec_send_packet(self.video_ctx, ptr::null());
                    if !self.audio_ctx.is_null() {
                        let _ = ffi::avcodec_send_packet(self.audio_ctx, ptr::null());
                        self.drain_audio_decoder(
                            audio_sink,
                            pending_audio,
                            pending_audio_pts,
                            audio_floor_us,
                        );
                    }
                    continue;
                }
                if ret < 0 {
                    return Err(MediaError::VideoDecode(ffmpeg_err_string(ret)));
                }
                let stream_idx = (*self.packet).stream_index;
                if stream_idx == self.video_stream_idx {
                    let send_ret = ffi::avcodec_send_packet(self.video_ctx, self.packet);
                    ffi::av_packet_unref(self.packet);
                    if send_ret < 0 && send_ret != ffi::AVERROR(ffi::EAGAIN) {
                        return Err(MediaError::VideoDecode(ffmpeg_err_string(send_ret)));
                    }
                } else if stream_idx == self.audio_stream_idx && !self.audio_ctx.is_null() {
                    let send_ret = ffi::avcodec_send_packet(self.audio_ctx, self.packet);
                    ffi::av_packet_unref(self.packet);
                    if send_ret >= 0 || send_ret == ffi::AVERROR(ffi::EAGAIN) {
                        self.drain_audio_decoder(
                            audio_sink,
                            pending_audio,
                            pending_audio_pts,
                            audio_floor_us,
                        );
                    }
                } else {
                    ffi::av_packet_unref(self.packet);
                }
            }
        }
    }

    fn drain_audio_decoder(
        &mut self,
        audio_sink: &AudioSink,
        pending_audio: &mut VecDeque<f32>,
        pending_audio_pts: &mut Option<i64>,
        audio_floor_us: i64,
    ) {
        if self.audio_ctx.is_null() {
            return;
        }
        unsafe {
            loop {
                let ret = ffi::avcodec_receive_frame(self.audio_ctx, self.audio_frame);
                if ret == ffi::AVERROR(ffi::EAGAIN) || ret == ffi::AVERROR_EOF || ret < 0 {
                    break;
                }
                let pts_us = frame_pts_us(self.audio_frame, self.audio_time_base);
                if pts_us + 20_000 >= audio_floor_us
                    && self.resample_audio_frame().is_ok()
                    && !self.audio_scratch.is_empty()
                {
                    if pending_audio.is_empty() {
                        let pushed = audio_sink.push_samples(&self.audio_scratch, Some(pts_us));
                        if pushed < self.audio_scratch.len() {
                            if pushed == 0 {
                                *pending_audio_pts = Some(pts_us);
                            }
                            pending_audio.extend(&self.audio_scratch[pushed..]);
                        }
                    } else {
                        pending_audio.extend(&self.audio_scratch);
                    }
                }
                ffi::av_frame_unref(self.audio_frame);
            }
        }
    }

    fn resample_audio_frame(&mut self) -> Result<()> {
        unsafe {
            let in_rate = (*self.audio_frame).sample_rate.max(8_000);
            let in_fmt =
                std::mem::transmute::<c_int, ffi::AVSampleFormat>((*self.audio_frame).format);
            let in_channels = (*self.audio_frame).ch_layout.nb_channels.max(1);

            if self.swr_ctx.is_null()
                || self.swr_in_rate != in_rate
                || self.swr_in_fmt != in_fmt
                || self.swr_in_channels != in_channels
            {
                if !self.swr_ctx.is_null() {
                    ffi::swr_free(&mut self.swr_ctx);
                }
                let mut out_layout: ffi::AVChannelLayout = std::mem::zeroed();
                ffi::av_channel_layout_default(&mut out_layout, self.audio_out_channels);

                let mut in_layout: ffi::AVChannelLayout = std::mem::zeroed();
                let layout_ret =
                    ffi::av_channel_layout_copy(&mut in_layout, &(*self.audio_frame).ch_layout);
                if layout_ret < 0 || in_layout.nb_channels <= 0 {
                    ffi::av_channel_layout_default(&mut in_layout, in_channels);
                }

                let ret = ffi::swr_alloc_set_opts2(
                    &mut self.swr_ctx,
                    &out_layout,
                    ffi::AVSampleFormat::AV_SAMPLE_FMT_FLT,
                    self.audio_out_rate,
                    &in_layout,
                    in_fmt,
                    in_rate,
                    0,
                    ptr::null_mut(),
                );
                ffi::av_channel_layout_uninit(&mut out_layout);
                ffi::av_channel_layout_uninit(&mut in_layout);
                if ret < 0 || self.swr_ctx.is_null() {
                    return Err(MediaError::AudioInit(ffmpeg_err_string(ret)));
                }
                let init_ret = ffi::swr_init(self.swr_ctx);
                if init_ret < 0 {
                    ffi::swr_free(&mut self.swr_ctx);
                    return Err(MediaError::AudioInit(ffmpeg_err_string(init_ret)));
                }
                self.swr_in_rate = in_rate;
                self.swr_in_fmt = in_fmt;
                self.swr_in_channels = in_channels;
            }

            let in_samples = (*self.audio_frame).nb_samples;
            if in_samples <= 0 {
                self.audio_scratch.clear();
                return Ok(());
            }

            let delay = ffi::swr_get_delay(self.swr_ctx, i64::from(in_rate));
            let max_out_samples = ffi::av_rescale_rnd(
                delay + i64::from(in_samples),
                i64::from(self.audio_out_rate),
                i64::from(in_rate),
                ffi::AVRounding::AV_ROUND_UP,
            )
            .max(1) as usize;

            let total_floats = max_out_samples * (self.audio_out_channels as usize);
            self.audio_scratch.resize(total_floats, 0.0);
            let out_ptr = self.audio_scratch.as_mut_ptr() as *mut u8;
            let converted = ffi::swr_convert(
                self.swr_ctx,
                &out_ptr,
                max_out_samples as c_int,
                (*self.audio_frame).extended_data as *const *const u8,
                in_samples,
            );
            if converted < 0 {
                self.audio_scratch.clear();
                return Err(MediaError::VideoDecode(ffmpeg_err_string(converted)));
            }
            self.audio_scratch
                .truncate((converted as usize) * (self.audio_out_channels as usize));
            Ok(())
        }
    }

    fn receive_video_frame(&mut self, recycle: &mut YuvFrame) -> Result<Option<DecodedYuv>> {
        unsafe {
            let ret = ffi::avcodec_receive_frame(self.video_ctx, self.raw_frame);
            if ret == ffi::AVERROR(ffi::EAGAIN) || ret == ffi::AVERROR_EOF {
                return Ok(None);
            }
            if ret < 0 {
                return Err(MediaError::VideoDecode(ffmpeg_err_string(ret)));
            }

            let pts_us = frame_pts_us(self.raw_frame, self.video_time_base);
            let raw_fmt =
                std::mem::transmute::<c_int, ffi::AVPixelFormat>((*self.raw_frame).format);
            let src_frame = if self.hw_accel.is_hardware() && raw_fmt == self.video_hw_pix_fmt {
                ffi::av_frame_unref(self.sw_frame);
                let xfer = ffi::av_hwframe_transfer_data(self.sw_frame, self.raw_frame, 0);
                if xfer < 0 {
                    ffi::av_frame_unref(self.raw_frame);
                    return Err(MediaError::VideoDecode(ffmpeg_err_string(xfer)));
                }
                (*self.sw_frame).colorspace = (*self.raw_frame).colorspace;
                (*self.sw_frame).color_range = (*self.raw_frame).color_range;
                (*self.sw_frame).pts = (*self.raw_frame).pts;
                self.sw_frame
            } else {
                if self.hw_accel.is_hardware() {
                    self.hw_accel = HwAccel::None;
                }
                self.raw_frame
            };

            let yuv = self.convert_avframe_to_yuv(src_frame, pts_us, recycle);
            ffi::av_frame_unref(self.raw_frame);
            ffi::av_frame_unref(self.sw_frame);
            yuv.map(|frame| Some(DecodedYuv { frame, pts_us }))
        }
    }

    unsafe fn convert_avframe_to_yuv(
        &mut self,
        frame: *mut ffi::AVFrame,
        pts_us: i64,
        recycle: &mut YuvFrame,
    ) -> Result<YuvFrame> {
        unsafe {
            let w = (*frame).width.max(0) as u32;
            let h = (*frame).height.max(0) as u32;
            if w == 0 || h == 0 {
                return Err(MediaError::VideoDecode(
                    "decoded video frame has zero dimensions".to_string(),
                ));
            }

            let pix_fmt = std::mem::transmute::<c_int, ffi::AVPixelFormat>((*frame).format);
            let color_space = if (*frame).colorspace == ffi::AVColorSpace::AVCOL_SPC_UNSPECIFIED {
                self.fallback_color_space
            } else {
                map_color_space((*frame).colorspace, w, h)
            };
            let color_range = if (*frame).color_range == ffi::AVColorRange::AVCOL_RANGE_UNSPECIFIED
            {
                if matches!(
                    pix_fmt,
                    ffi::AVPixelFormat::AV_PIX_FMT_YUVJ420P
                        | ffi::AVPixelFormat::AV_PIX_FMT_YUVJ422P
                        | ffi::AVPixelFormat::AV_PIX_FMT_YUVJ444P
                ) {
                    YuvColorRange::Full
                } else {
                    self.fallback_color_range
                }
            } else {
                map_color_range((*frame).color_range, pix_fmt)
            };

            let pts_ms = pts_us / 1000;
            let mut out = std::mem::replace(recycle, YuvFrame::empty());

            if pix_fmt == ffi::AVPixelFormat::AV_PIX_FMT_NV12 {
                copy_plane_into(
                    &mut out.y_plane,
                    (*frame).data[0],
                    (*frame).linesize[0],
                    w as usize,
                    h as usize,
                );
                let uv_w = (w.div_ceil(2) * 2) as usize;
                let uv_h = h.div_ceil(2) as usize;
                copy_plane_into(
                    &mut out.u_plane,
                    (*frame).data[1],
                    (*frame).linesize[1],
                    uv_w,
                    uv_h,
                );
                out.v_plane.clear();
                out.width = w;
                out.height = h;
                out.format = YuvFormat::Nv12;
                out.color_space = color_space;
                out.color_range = color_range;
                out.y_stride = w;
                out.u_stride = uv_w as u32;
                out.v_stride = 0;
                out.pts_ms = pts_ms;
                out.seq = 0;
                return Ok(out);
            }

            if pix_fmt == ffi::AVPixelFormat::AV_PIX_FMT_YUV420P
                || pix_fmt == ffi::AVPixelFormat::AV_PIX_FMT_YUVJ420P
            {
                pack_yuv420p_into(&mut out, frame, w, h, color_space, color_range, pts_ms);
                return Ok(out);
            }

            let sws_src_fmt = match pix_fmt {
                ffi::AVPixelFormat::AV_PIX_FMT_YUVJ422P => ffi::AVPixelFormat::AV_PIX_FMT_YUV422P,
                ffi::AVPixelFormat::AV_PIX_FMT_YUVJ444P => ffi::AVPixelFormat::AV_PIX_FMT_YUV444P,
                other => other,
            };

            let iw = w as c_int;
            let ih = h as c_int;
            if self.sws_ctx.is_null()
                || self.sws_src_fmt != sws_src_fmt
                || self.sws_w != iw
                || self.sws_h != ih
            {
                if !self.sws_ctx.is_null() {
                    ffi::sws_freeContext(self.sws_ctx);
                }
                self.sws_ctx = ffi::sws_getContext(
                    iw,
                    ih,
                    sws_src_fmt,
                    iw,
                    ih,
                    ffi::AVPixelFormat::AV_PIX_FMT_YUV420P,
                    ffmpeg_next::software::scaling::flag::Flags::BILINEAR.bits(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                if self.sws_ctx.is_null() {
                    return Err(MediaError::VideoDecode(
                        "failed to create libswscale context".to_string(),
                    ));
                }

                if !self.sws_dst_frame.is_null() {
                    ffi::av_frame_free(&mut self.sws_dst_frame);
                }
                self.sws_dst_frame = ffi::av_frame_alloc();
                if self.sws_dst_frame.is_null() {
                    return Err(MediaError::VideoDecode(
                        "failed to allocate swscale output frame".to_string(),
                    ));
                }
                (*self.sws_dst_frame).format = ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as c_int;
                (*self.sws_dst_frame).width = iw;
                (*self.sws_dst_frame).height = ih;
                let buf_ret = ffi::av_frame_get_buffer(self.sws_dst_frame, 32);
                if buf_ret < 0 {
                    ffi::av_frame_free(&mut self.sws_dst_frame);
                    return Err(MediaError::VideoDecode(ffmpeg_err_string(buf_ret)));
                }

                self.sws_src_fmt = sws_src_fmt;
                self.sws_w = iw;
                self.sws_h = ih;
            }

            let scaled = ffi::sws_scale(
                self.sws_ctx,
                (*frame).data.as_ptr() as *const *const u8,
                (*frame).linesize.as_ptr(),
                0,
                ih,
                (*self.sws_dst_frame).data.as_mut_ptr(),
                (*self.sws_dst_frame).linesize.as_mut_ptr(),
            );
            if scaled <= 0 {
                return Err(MediaError::VideoDecode(
                    "libswscale conversion produced zero rows".to_string(),
                ));
            }

            pack_yuv420p_into(
                &mut out,
                self.sws_dst_frame,
                w,
                h,
                color_space,
                color_range,
                pts_ms,
            );
            Ok(out)
        }
    }

    fn seek_to_us(&mut self, target_us: i64, recycle: &mut YuvFrame) -> Result<Option<DecodedYuv>> {
        unsafe {
            let clamped = target_us.max(0);
            let ret = ffi::av_seek_frame(self.fmt_ctx, -1, clamped, ffi::AVSEEK_FLAG_BACKWARD);
            if ret < 0 {
                let fallback = ffi::av_seek_frame(self.fmt_ctx, -1, 0, ffi::AVSEEK_FLAG_BACKWARD);
                if fallback < 0 {
                    return Err(MediaError::SeekFailed(ffmpeg_err_string(ret)));
                }
            }
            ffi::avcodec_flush_buffers(self.video_ctx);
            if !self.audio_ctx.is_null() {
                ffi::avcodec_flush_buffers(self.audio_ctx);
            }
        }

        let half_frame_us = (500_000.0 / self.fps.max(1.0)).round() as i64;
        let mut demux_eof = false;
        let mut last_frame: Option<DecodedYuv> = None;
        loop {
            match self.decode_next_video_only(&mut demux_eof, recycle)? {
                Some(frame) => {
                    let reached = target_us <= 0 || frame.pts_us + half_frame_us >= target_us;
                    if let Some(prev) = last_frame.replace(frame) {
                        *recycle = prev.frame;
                    }
                    if reached {
                        return Ok(last_frame);
                    }
                }
                None => return Ok(last_frame),
            }
        }
    }

    fn step_backward_to_us(
        &mut self,
        target_us: i64,
        before_pts_us: i64,
        recycle: &mut YuvFrame,
    ) -> Result<Option<DecodedYuv>> {
        let seek_anchor = (target_us - 500_000).max(0);
        unsafe {
            let _ = ffi::av_seek_frame(self.fmt_ctx, -1, seek_anchor, ffi::AVSEEK_FLAG_BACKWARD);
            ffi::avcodec_flush_buffers(self.video_ctx);
            if !self.audio_ctx.is_null() {
                ffi::avcodec_flush_buffers(self.audio_ctx);
            }
        }

        let mut demux_eof = false;
        let mut best: Option<DecodedYuv> = None;
        loop {
            match self.decode_next_video_only(&mut demux_eof, recycle)? {
                Some(frame) => {
                    if frame.pts_us >= before_pts_us && best.is_some() {
                        *recycle = frame.frame;
                        return Ok(best);
                    }
                    let done = frame.pts_us >= target_us;
                    if let Some(prev) = best.replace(frame) {
                        *recycle = prev.frame;
                    }
                    if done {
                        return Ok(best);
                    }
                }
                None => return Ok(best),
            }
        }
    }
}

impl Drop for DecodeEngine {
    fn drop(&mut self) {
        unsafe {
            if !self.sws_ctx.is_null() {
                ffi::sws_freeContext(self.sws_ctx);
                self.sws_ctx = ptr::null_mut();
            }
            if !self.sws_dst_frame.is_null() {
                ffi::av_frame_free(&mut self.sws_dst_frame);
            }
            if !self.swr_ctx.is_null() {
                ffi::swr_free(&mut self.swr_ctx);
            }
            if !self.raw_frame.is_null() {
                ffi::av_frame_free(&mut self.raw_frame);
            }
            if !self.sw_frame.is_null() {
                ffi::av_frame_free(&mut self.sw_frame);
            }
            if !self.audio_frame.is_null() {
                ffi::av_frame_free(&mut self.audio_frame);
            }
            if !self.packet.is_null() {
                ffi::av_packet_free(&mut self.packet);
            }
            if !self.audio_ctx.is_null() {
                ffi::avcodec_free_context(&mut self.audio_ctx);
            }
            free_video_decoder(self.video_ctx, self.video_hw_ctx, self.video_opaque_fmt);
            self.video_ctx = ptr::null_mut();
            self.video_hw_ctx = ptr::null_mut();
            self.video_opaque_fmt = ptr::null_mut();
            if !self.fmt_ctx.is_null() {
                ffi::avformat_close_input(&mut self.fmt_ctx);
            }
        }
    }
}

type OpenedVideoDecoder = (
    *mut ffi::AVCodecContext,
    *mut ffi::AVBufferRef,
    ffi::AVPixelFormat,
    *mut ffi::AVPixelFormat,
    HwAccel,
    String,
);

unsafe fn open_video_decoder(
    codecpar: *const ffi::AVCodecParameters,
    allow_hw_accel: bool,
) -> Result<OpenedVideoDecoder> {
    unsafe {
        let codec = ffi::avcodec_find_decoder((*codecpar).codec_id);
        if codec.is_null() {
            return Err(MediaError::UnsupportedCodec(format!(
                "codec id {}",
                (*codecpar).codec_id as i32
            )));
        }
        let codec_name = if (*codec).name.is_null() {
            "unknown".to_string()
        } else {
            CStr::from_ptr((*codec).name).to_string_lossy().into_owned()
        };

        if allow_hw_accel
            && let Some((ctx, hw_ctx, hw_pix_fmt, opaque, accel)) =
                try_open_hw_decoder(codec, codecpar)
        {
            return Ok((ctx, hw_ctx, hw_pix_fmt, opaque, accel, codec_name));
        }

        let ctx = ffi::avcodec_alloc_context3(codec);
        if ctx.is_null() {
            return Err(MediaError::VideoOpen(
                "failed to allocate video codec context".to_string(),
            ));
        }
        let ret = ffi::avcodec_parameters_to_context(ctx, codecpar);
        if ret < 0 {
            let mut c = ctx;
            ffi::avcodec_free_context(&mut c);
            return Err(MediaError::VideoOpen(ffmpeg_err_string(ret)));
        }
        (*ctx).thread_count = 0;
        (*ctx).thread_type = (ffi::FF_THREAD_FRAME | ffi::FF_THREAD_SLICE) as c_int;

        let open_ret = ffi::avcodec_open2(ctx, codec, ptr::null_mut());
        if open_ret < 0 {
            let mut c = ctx;
            ffi::avcodec_free_context(&mut c);
            return Err(MediaError::UnsupportedCodec(ffmpeg_err_string(open_ret)));
        }

        Ok((
            ctx,
            ptr::null_mut(),
            ffi::AVPixelFormat::AV_PIX_FMT_NONE,
            ptr::null_mut(),
            HwAccel::None,
            codec_name,
        ))
    }
}

unsafe fn try_open_hw_decoder(
    codec: *const ffi::AVCodec,
    codecpar: *const ffi::AVCodecParameters,
) -> Option<(
    *mut ffi::AVCodecContext,
    *mut ffi::AVBufferRef,
    ffi::AVPixelFormat,
    *mut ffi::AVPixelFormat,
    HwAccel,
)> {
    let (hw_type, accel) = platform_hw_device_type()?;
    unsafe {
        let mut hw_pix_fmt = ffi::AVPixelFormat::AV_PIX_FMT_NONE;
        let mut i = 0;
        loop {
            let cfg = ffi::avcodec_get_hw_config(codec, i);
            if cfg.is_null() {
                break;
            }
            if ((*cfg).methods & (ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as c_int)) != 0
                && (*cfg).device_type == hw_type
            {
                hw_pix_fmt = (*cfg).pix_fmt;
                break;
            }
            i += 1;
        }
        if hw_pix_fmt == ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            return None;
        }

        let hw_ctx = create_hw_device_ctx(hw_type)?;
        let ctx = ffi::avcodec_alloc_context3(codec);
        if ctx.is_null() {
            let mut hc = hw_ctx;
            ffi::av_buffer_unref(&mut hc);
            return None;
        }
        if ffi::avcodec_parameters_to_context(ctx, codecpar) < 0 {
            let mut c = ctx;
            ffi::avcodec_free_context(&mut c);
            let mut hc = hw_ctx;
            ffi::av_buffer_unref(&mut hc);
            return None;
        }

        let opaque = Box::into_raw(Box::new(hw_pix_fmt));
        (*ctx).opaque = opaque as *mut c_void;
        (*ctx).get_format = Some(hw_get_format);
        (*ctx).hw_device_ctx = ffi::av_buffer_ref(hw_ctx);
        if (*ctx).hw_device_ctx.is_null() {
            free_video_decoder(ctx, hw_ctx, opaque);
            return None;
        }

        if ffi::avcodec_open2(ctx, codec, ptr::null_mut()) < 0 {
            free_video_decoder(ctx, hw_ctx, opaque);
            return None;
        }

        Some((ctx, hw_ctx, hw_pix_fmt, opaque, accel))
    }
}

fn platform_hw_device_type() -> Option<(ffi::AVHWDeviceType, HwAccel)> {
    #[cfg(target_os = "linux")]
    {
        Some((ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, HwAccel::VaApi))
    }
    #[cfg(target_os = "macos")]
    {
        Some((
            ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
            HwAccel::VideoToolbox,
        ))
    }
    #[cfg(target_os = "windows")]
    {
        Some((
            ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
            HwAccel::D3d11va,
        ))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

unsafe fn create_hw_device_ctx(hw_type: ffi::AVHWDeviceType) -> Option<*mut ffi::AVBufferRef> {
    unsafe {
        let mut hw_ctx: *mut ffi::AVBufferRef = ptr::null_mut();
        if ffi::av_hwdevice_ctx_create(&mut hw_ctx, hw_type, ptr::null(), ptr::null_mut(), 0) >= 0
            && !hw_ctx.is_null()
        {
            return Some(hw_ctx);
        }

        #[cfg(target_os = "linux")]
        if hw_type == ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI {
            for dev in [c"/dev/dri/renderD129", c"/dev/dri/renderD128"] {
                let mut candidate: *mut ffi::AVBufferRef = ptr::null_mut();
                if ffi::av_hwdevice_ctx_create(
                    &mut candidate,
                    hw_type,
                    dev.as_ptr(),
                    ptr::null_mut(),
                    0,
                ) >= 0
                    && !candidate.is_null()
                {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

unsafe extern "C" fn hw_get_format(
    ctx: *mut ffi::AVCodecContext,
    pix_fmts: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    unsafe {
        let target = if !ctx.is_null() && !(*ctx).opaque.is_null() {
            *((*ctx).opaque as *const ffi::AVPixelFormat)
        } else {
            ffi::AVPixelFormat::AV_PIX_FMT_NONE
        };
        let mut p = pix_fmts;
        while !p.is_null() && *p != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == target {
                return *p;
            }
            p = p.add(1);
        }
        if !pix_fmts.is_null() && *pix_fmts != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            return *pix_fmts;
        }
        ffi::AVPixelFormat::AV_PIX_FMT_NONE
    }
}

unsafe fn open_audio_decoder(
    codecpar: *const ffi::AVCodecParameters,
) -> Result<(*mut ffi::AVCodecContext, String)> {
    unsafe {
        let codec = ffi::avcodec_find_decoder((*codecpar).codec_id);
        if codec.is_null() {
            return Err(MediaError::UnsupportedCodec("audio codec".to_string()));
        }
        let name = if (*codec).name.is_null() {
            "unknown".to_string()
        } else {
            CStr::from_ptr((*codec).name).to_string_lossy().into_owned()
        };
        let ctx = ffi::avcodec_alloc_context3(codec);
        if ctx.is_null() {
            return Err(MediaError::VideoOpen(
                "failed to allocate audio codec context".to_string(),
            ));
        }
        let ret = ffi::avcodec_parameters_to_context(ctx, codecpar);
        if ret < 0 {
            let mut c = ctx;
            ffi::avcodec_free_context(&mut c);
            return Err(MediaError::VideoOpen(ffmpeg_err_string(ret)));
        }
        let open_ret = ffi::avcodec_open2(ctx, codec, ptr::null_mut());
        if open_ret < 0 {
            let mut c = ctx;
            ffi::avcodec_free_context(&mut c);
            return Err(MediaError::UnsupportedCodec(ffmpeg_err_string(open_ret)));
        }
        Ok((ctx, name))
    }
}

unsafe fn free_video_decoder(
    mut ctx: *mut ffi::AVCodecContext,
    mut hw_ctx: *mut ffi::AVBufferRef,
    opaque: *mut ffi::AVPixelFormat,
) {
    unsafe {
        if !ctx.is_null() {
            (*ctx).opaque = ptr::null_mut();
            ffi::avcodec_free_context(&mut ctx);
        }
        if !opaque.is_null() {
            drop(Box::from_raw(opaque));
        }
        if !hw_ctx.is_null() {
            ffi::av_buffer_unref(&mut hw_ctx);
        }
    }
}

unsafe fn pack_yuv420p_into(
    out: &mut YuvFrame,
    frame: *mut ffi::AVFrame,
    w: u32,
    h: u32,
    color_space: YuvColorSpace,
    color_range: YuvColorRange,
    pts_ms: i64,
) {
    unsafe {
        let cw = w.div_ceil(2) as usize;
        let ch = h.div_ceil(2) as usize;
        copy_plane_into(
            &mut out.y_plane,
            (*frame).data[0],
            (*frame).linesize[0],
            w as usize,
            h as usize,
        );
        copy_plane_into(
            &mut out.u_plane,
            (*frame).data[1],
            (*frame).linesize[1],
            cw,
            ch,
        );
        copy_plane_into(
            &mut out.v_plane,
            (*frame).data[2],
            (*frame).linesize[2],
            cw,
            ch,
        );
        out.width = w;
        out.height = h;
        out.format = YuvFormat::Yuv420p;
        out.color_space = color_space;
        out.color_range = color_range;
        out.y_stride = w;
        out.u_stride = cw as u32;
        out.v_stride = cw as u32;
        out.pts_ms = pts_ms;
        out.seq = 0;
    }
}

unsafe fn copy_plane_into(
    out: &mut Vec<u8>,
    ptr: *const u8,
    linesize: c_int,
    row_bytes: usize,
    rows: usize,
) {
    let total = row_bytes * rows;
    out.resize(total, 0);
    if ptr.is_null() || row_bytes == 0 || rows == 0 {
        out.fill(0);
        return;
    }
    unsafe {
        let stride = linesize as isize;
        for row in 0..rows {
            let src = ptr.offset(row as isize * stride);
            let dst = out.as_mut_ptr().add(row * row_bytes);
            ptr::copy_nonoverlapping(src, dst, row_bytes);
        }
    }
}

unsafe fn extract_fps(stream: *const ffi::AVStream) -> (f64, u32, u32) {
    unsafe {
        let avg = (*stream).avg_frame_rate;
        let r = if avg.num > 0 && avg.den > 0 {
            avg
        } else {
            (*stream).r_frame_rate
        };
        if r.num > 0 && r.den > 0 {
            (
                f64::from(r.num) / f64::from(r.den),
                r.num as u32,
                r.den as u32,
            )
        } else {
            (30.0, 30, 1)
        }
    }
}

unsafe fn extract_duration_ms(
    fmt_ctx: *const ffi::AVFormatContext,
    stream: *const ffi::AVStream,
) -> i64 {
    unsafe {
        if (*fmt_ctx).duration != ffi::AV_NOPTS_VALUE && (*fmt_ctx).duration > 0 {
            return (*fmt_ctx).duration / 1000;
        }
        let s_dur = (*stream).duration;
        let tb = (*stream).time_base;
        if s_dur != ffi::AV_NOPTS_VALUE && s_dur > 0 && tb.den > 0 {
            return ffi::av_rescale_q(s_dur, tb, ffi::AVRational { num: 1, den: 1000 });
        }
        0
    }
}

unsafe fn frame_pts_us(frame: *const ffi::AVFrame, tb: ffi::AVRational) -> i64 {
    unsafe {
        let ts = if (*frame).best_effort_timestamp != ffi::AV_NOPTS_VALUE {
            (*frame).best_effort_timestamp
        } else if (*frame).pts != ffi::AV_NOPTS_VALUE {
            (*frame).pts
        } else {
            return 0;
        };
        if tb.den <= 0 {
            return 0;
        }
        ffi::av_rescale_q(
            ts,
            tb,
            ffi::AVRational {
                num: 1,
                den: 1_000_000,
            },
        )
        .max(0)
    }
}

fn map_color_space(cs: ffi::AVColorSpace, width: u32, height: u32) -> YuvColorSpace {
    match cs {
        ffi::AVColorSpace::AVCOL_SPC_BT709 => YuvColorSpace::Bt709,
        ffi::AVColorSpace::AVCOL_SPC_BT470BG
        | ffi::AVColorSpace::AVCOL_SPC_SMPTE170M
        | ffi::AVColorSpace::AVCOL_SPC_SMPTE240M
        | ffi::AVColorSpace::AVCOL_SPC_FCC => YuvColorSpace::Bt601,
        ffi::AVColorSpace::AVCOL_SPC_BT2020_NCL | ffi::AVColorSpace::AVCOL_SPC_BT2020_CL => {
            YuvColorSpace::Bt2020
        }
        _ => {
            if height >= 720 || width >= 1280 {
                YuvColorSpace::Bt709
            } else {
                YuvColorSpace::Bt601
            }
        }
    }
}

fn map_color_range(range: ffi::AVColorRange, pix_fmt: ffi::AVPixelFormat) -> YuvColorRange {
    if range == ffi::AVColorRange::AVCOL_RANGE_JPEG
        || matches!(
            pix_fmt,
            ffi::AVPixelFormat::AV_PIX_FMT_YUVJ420P
                | ffi::AVPixelFormat::AV_PIX_FMT_YUVJ422P
                | ffi::AVPixelFormat::AV_PIX_FMT_YUVJ444P
        )
    {
        YuvColorRange::Full
    } else {
        YuvColorRange::Limited
    }
}

fn path_to_cstring(path: &Path) -> Result<CString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| MediaError::VideoOpen("path contains interior NUL byte".to_string()))
    }
    #[cfg(not(unix))]
    {
        let text = path
            .to_str()
            .ok_or_else(|| MediaError::VideoOpen("path contains non-UTF-8 bytes".to_string()))?;
        CString::new(text)
            .map_err(|_| MediaError::VideoOpen("path contains interior NUL byte".to_string()))
    }
}

fn ffmpeg_err_string(errnum: c_int) -> String {
    let mut buf = [0i8; 256];
    unsafe {
        if ffi::av_strerror(errnum, buf.as_mut_ptr(), buf.len()) == 0 {
            return CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned();
        }
    }
    format!("FFmpeg error {errnum}")
}
