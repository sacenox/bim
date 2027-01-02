use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rim_media::{
    AudioBackend, AudioRingBuffer, AudioSink, HwAccel, VideoOpenOptions, VideoPlayer, YuvFormat,
    YuvFrame,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("rim_video_{prefix}_{pid}_{id}"));
        fs::create_dir_all(&path).expect("create tempdir");
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_ffmpeg(args: &[&str]) {
    let output = Command::new("ffmpeg")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .args(args)
        .output()
        .expect("spawn ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn generate_h264_aac_mp4(path: &Path, duration_s: &str) {
    let out = path.to_str().expect("utf-8 path");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=size=320x240:rate=30:duration={duration_s}"),
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency=440:sample_rate=48000:duration={duration_s}"),
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "15",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-shortest",
        out,
    ]);
}

fn assert_valid_yuv_frame(frame: &YuvFrame, expected_w: u32, expected_h: u32) {
    assert_eq!(frame.width, expected_w);
    assert_eq!(frame.height, expected_h);
    assert!(frame.y_stride >= expected_w);
    assert_eq!(
        frame.y_slice().len(),
        frame.y_stride as usize * expected_h as usize
    );
    assert!(frame.y_slice().iter().any(|&b| b > 16));

    let ch = expected_h.div_ceil(2) as usize;
    match frame.format {
        YuvFormat::Nv12 => {
            let min_uv = expected_w.div_ceil(2) * 2;
            assert!(frame.u_stride >= min_uv);
            assert_eq!(frame.u_slice().len(), frame.u_stride as usize * ch);
            assert!(frame.u_slice().iter().any(|&b| b != 0));
            assert_eq!(frame.v_stride, 0);
            assert!(frame.v_slice().is_empty());
        }
        YuvFormat::Yuv420p => {
            let min_c = expected_w.div_ceil(2);
            assert!(frame.u_stride >= min_c);
            assert!(frame.v_stride >= min_c);
            assert_eq!(frame.u_slice().len(), frame.u_stride as usize * ch);
            assert_eq!(frame.v_slice().len(), frame.v_stride as usize * ch);
            assert!(frame.u_slice().iter().any(|&b| b != 0));
            assert!(frame.v_slice().iter().any(|&b| b != 0));
        }
    }

    let rgba = frame.to_rgba8();
    assert_eq!(rgba.len(), expected_w as usize * expected_h as usize * 4);
    assert!(rgba.iter().step_by(4).any(|&r| r > 20));
    assert_eq!(rgba[3], 255);
}

#[test]
fn audio_ring_buffer_lock_free_wrap_and_clear() {
    let ring = AudioRingBuffer::new(256);
    assert_eq!(ring.capacity(), 256);
    assert_eq!(ring.available_read(), 0);
    assert_eq!(ring.available_write(), 256);

    let data: Vec<f32> = (0..200).map(|i| i as f32).collect();
    assert_eq!(ring.push_interleaved(&data), 200);
    assert_eq!(ring.available_read(), 200);

    let mut out = vec![0.0f32; 150];
    assert_eq!(ring.pop_interleaved(&mut out), 150);
    assert_eq!(out[0], 0.0);
    assert_eq!(out[149], 149.0);
    assert_eq!(ring.available_read(), 50);

    let more: Vec<f32> = (200..380).map(|i| i as f32).collect();
    assert_eq!(ring.push_interleaved(&more), 180);
    assert_eq!(ring.available_read(), 230);

    ring.clear();
    assert_eq!(ring.available_read(), 0);
    let mut empty = vec![0.0f32; 32];
    assert_eq!(ring.pop_interleaved(&mut empty), 0);
}

#[test]
fn h264_aac_vaapi_and_software_decode_transport_seek_step_loop_eof() {
    let dir = TempDir::new("h264_aac");
    let mp4 = dir.join("clip.mp4");
    generate_h264_aac_mp4(&mp4, "2.0");

    let hw_player = VideoPlayer::open(&mp4).expect("open h264 mp4 with hw");
    let info = hw_player.info();
    assert_eq!(info.width, 320);
    assert_eq!(info.height, 240);
    assert!(info.duration_ms >= 1800 && info.duration_ms <= 2300);
    assert!((info.fps - 30.0).abs() < 1.0);
    assert_eq!(info.video_codec, "h264");
    assert!(info.has_audio);
    assert_eq!(info.audio_codec.as_deref(), Some("aac"));
    #[cfg(target_os = "linux")]
    assert_eq!(
        info.hw_accel,
        HwAccel::VaApi,
        "expected VA-API hardware decode on Hulk"
    );

    let f0 = hw_player.current_frame().expect("immediate frame 0");
    println!(
        "H264+AAC: codec={} hw={:?} audio={:?} fmt={:?} cs={:?} range={:?}",
        info.video_codec,
        info.hw_accel,
        info.audio_backend,
        f0.format,
        f0.color_space,
        f0.color_range
    );
    assert_valid_yuv_frame(&f0, 320, 240);
    let rgba = hw_player
        .copy_current_frame_rgba()
        .expect("copy rgba frame 0");
    assert_eq!(rgba.len(), 320 * 240 * 4);
    assert!(!hw_player.is_playing());
    assert!(!hw_player.is_eof());

    let polled_once = hw_player.poll_frame(|f| f.seq);
    assert!(polled_once.is_some());
    assert!(hw_player.poll_frame(|f| f.seq).is_none());

    hw_player.seek_ms(800);
    let paused_pos = hw_player.position_ms();
    assert!(
        (600..=1000).contains(&paused_pos),
        "paused seek position_ms={paused_pos}"
    );
    let f_seek = hw_player.current_frame().expect("frame after seek");
    assert_valid_yuv_frame(&f_seek, 320, 240);
    assert!(f_seek.seq > f0.seq);

    hw_player.step_frame(1);
    assert!(!hw_player.is_playing());
    let f_step1 = hw_player.current_frame().expect("frame after step +1");
    assert!(f_step1.pts_ms >= f_seek.pts_ms);
    assert!(f_step1.seq > f_seek.seq);

    hw_player.step_frame(3);
    let f_step4 = hw_player.current_frame().expect("frame after step +3");
    assert!(f_step4.pts_ms > f_step1.pts_ms);

    hw_player.step_frame(-2);
    let f_back = hw_player.current_frame().expect("frame after step -2");
    assert!(f_back.pts_ms < f_step4.pts_ms);

    hw_player.set_muted(true);
    assert!(hw_player.is_muted());
    hw_player.set_volume(0.4);
    assert!(!hw_player.is_muted());
    assert!((hw_player.volume() - 0.4).abs() < 0.01);
    hw_player.set_volume(2.5);
    assert_eq!(hw_player.volume(), 1.0);
    hw_player.set_volume(-1.0);
    assert_eq!(hw_player.volume(), 0.0);
    hw_player.set_muted(true);

    hw_player.seek_ms(100);
    let start_pos = hw_player.position_ms();
    let start_seq = hw_player.current_frame().unwrap().seq;
    hw_player.play();
    assert!(hw_player.is_playing());
    thread::sleep(Duration::from_millis(350));
    let progressed_pos = hw_player.position_ms();
    let progressed_seq = hw_player.current_frame().unwrap().seq;
    assert!(
        progressed_pos > start_pos + 100,
        "expected playback progression: start={start_pos}, now={progressed_pos}"
    );
    assert!(progressed_seq > start_seq);

    hw_player.seek_relative_ms(400);
    assert!(hw_player.is_playing());
    let after_rel = hw_player.position_ms();
    assert!(after_rel >= progressed_pos + 200);

    hw_player.toggle_play();
    assert!(!hw_player.is_playing());

    hw_player.set_loop(true);
    assert!(hw_player.is_looping());
    hw_player.seek_ms(1850);
    hw_player.play();
    thread::sleep(Duration::from_millis(450));
    assert!(hw_player.is_playing());
    assert!(!hw_player.is_eof());
    assert!(
        hw_player.position_ms() < 1500,
        "expected loop wrap near start, got {}",
        hw_player.position_ms()
    );

    hw_player.set_loop(false);
    hw_player.seek_ms(1850);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !hw_player.is_eof() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(hw_player.is_eof());
    assert!(!hw_player.is_playing());

    hw_player.play();
    assert!(hw_player.is_playing());
    assert!(!hw_player.is_eof());
    hw_player.pause();
    drop(hw_player);

    let sw_player = VideoPlayer::open_with_options(
        &mp4,
        VideoOpenOptions {
            allow_hw_accel: false,
            enable_audio: false,
        },
    )
    .expect("open h264 mp4 software fallback");
    let sw_info = sw_player.info();
    assert_eq!(sw_info.hw_accel, HwAccel::None);
    assert_eq!(sw_info.audio_backend, AudioBackend::Silent);
    let sw_f0 = sw_player.current_frame().expect("sw frame 0");
    assert_eq!(sw_f0.format, YuvFormat::Yuv420p);
    assert_valid_yuv_frame(&sw_f0, 320, 240);
}

#[test]
fn vp9_opus_webm_decodes_and_plays() {
    let dir = TempDir::new("vp9_opus");
    let webm = dir.join("clip.webm");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=25:duration=1.0",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=520:sample_rate=48000:duration=1.0",
        "-c:v",
        "libvpx-vp9",
        "-deadline",
        "realtime",
        "-cpu-used",
        "8",
        "-c:a",
        "libopus",
        "-b:a",
        "64k",
        "-shortest",
        webm.to_str().unwrap(),
    ]);

    let player = VideoPlayer::open(&webm).expect("open vp9 webm");
    let info = player.info();
    assert_eq!(info.width, 320);
    assert_eq!(info.height, 240);
    assert_eq!(info.video_codec, "vp9");
    assert!(info.has_audio);
    assert_eq!(info.audio_codec.as_deref(), Some("opus"));

    let f0 = player.current_frame().expect("vp9 frame 0");
    println!(
        "VP9+Opus: codec={} hw={:?} audio={:?} fmt={:?}",
        info.video_codec, info.hw_accel, info.audio_backend, f0.format
    );
    assert_valid_yuv_frame(&f0, 320, 240);

    player.set_muted(true);
    player.play();
    thread::sleep(Duration::from_millis(250));
    assert!(player.position_ms() > 50);
    player.pause();
}

#[test]
fn video_only_odd_dimensions_and_10bit_hevc_normalize_cleanly() {
    let dir = TempDir::new("variants");

    let vid_only = dir.join("video_only.mp4");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=24:duration=0.6",
        "-an",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        vid_only.to_str().unwrap(),
    ]);
    let p_only = VideoPlayer::open(&vid_only).expect("open video-only");
    let info_only = p_only.info();
    assert!(!info_only.has_audio);
    assert!(info_only.audio_codec.is_none());
    assert_eq!(info_only.audio_backend, AudioBackend::Silent);
    assert_valid_yuv_frame(&p_only.current_frame().unwrap(), 320, 240);

    p_only.play();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !p_only.is_eof() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(p_only.is_eof());
    drop(p_only);

    let odd_mp4 = dir.join("odd_yuv444.mp4");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=orange:size=321x241:rate=24:duration=0.5",
        "-an",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv444p",
        odd_mp4.to_str().unwrap(),
    ]);
    let p_odd = VideoPlayer::open(&odd_mp4).expect("open odd yuv444p mp4");
    let info_odd = p_odd.info();
    assert_eq!(info_odd.width, 321);
    assert_eq!(info_odd.height, 241);
    let f_odd = p_odd.current_frame().expect("odd frame 0");
    assert_eq!(f_odd.format, YuvFormat::Yuv420p);
    assert_valid_yuv_frame(&f_odd, 321, 241);
    drop(p_odd);

    let hevc10 = dir.join("hevc_10bit.mp4");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=24:duration=0.5",
        "-an",
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p10le",
        hevc10.to_str().unwrap(),
    ]);
    let p_hevc = VideoPlayer::open(&hevc10).expect("open 10-bit hevc mp4");
    let info_hevc = p_hevc.info();
    assert_eq!(info_hevc.width, 320);
    assert_eq!(info_hevc.height, 240);
    assert_eq!(info_hevc.video_codec, "hevc");
    let f_hevc = p_hevc.current_frame().expect("hevc10 frame 0");
    println!(
        "HEVC10: codec={} hw={:?} fmt={:?} {}x{}",
        info_hevc.video_codec, info_hevc.hw_accel, f_hevc.format, f_hevc.width, f_hevc.height
    );
    assert_valid_yuv_frame(&f_hevc, 320, 240);
}

#[test]
fn video_error_paths_and_boundary_seeks() {
    let dir = TempDir::new("errors");
    let missing = dir.join("does_not_exist.mp4");
    assert!(VideoPlayer::open(&missing).is_err());

    let not_video = dir.join("notes.txt");
    fs::write(&not_video, "plain text, not a video container\n").expect("write txt");
    assert!(VideoPlayer::open(&not_video).is_err());

    let mp4 = dir.join("bounds.mp4");
    generate_h264_aac_mp4(&mp4, "0.6");
    let player = VideoPlayer::open_with_options(
        &mp4,
        VideoOpenOptions {
            allow_hw_accel: true,
            enable_audio: false,
        },
    )
    .expect("open bounds mp4");

    player.step_frame(0);
    player.step_frame(-1);
    assert_eq!(player.position_ms(), 0);
    player.seek_ms(-500);
    assert_eq!(player.position_ms(), 0);
    player.seek_ms(999_999);
    assert!(player.position_ms() <= player.duration_ms());
}

#[test]
fn headless_no_pipewire_falls_back_cleanly_to_monotonic_clock() {
    if std::env::var_os("RIM_MEDIA_HEADLESS_CHILD").is_some() {
        let sink = AudioSink::open(true);
        assert_eq!(sink.backend(), AudioBackend::Silent);
        assert!(!sink.is_hardware_active());

        let dir = TempDir::new("headless_child");
        let mp4 = dir.join("clip.mp4");
        generate_h264_aac_mp4(&mp4, "1.0");

        let player = VideoPlayer::open(&mp4).expect("open in headless env");
        assert_eq!(player.info().audio_backend, AudioBackend::Silent);
        assert_valid_yuv_frame(&player.current_frame().unwrap(), 320, 240);

        player.play();
        thread::sleep(Duration::from_millis(250));
        assert!(player.position_ms() > 80);
        player.pause();
        return;
    }

    let empty_runtime = TempDir::new("empty_xdg_runtime");
    let exe = std::env::current_exe().expect("current test exe");
    let output = Command::new(exe)
        .arg("--exact")
        .arg("headless_no_pipewire_falls_back_cleanly_to_monotonic_clock")
        .arg("--nocapture")
        .env("RIM_MEDIA_HEADLESS_CHILD", "1")
        .env("XDG_RUNTIME_DIR", &empty_runtime.path)
        .env_remove("PIPEWIRE_REMOTE")
        .output()
        .expect("run headless child test");
    assert!(
        output.status.success(),
        "headless child test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn concurrent_open_play_seek_and_raii_drop() {
    let dir = TempDir::new("concurrent");
    let mp4 = dir.join("shared.mp4");
    generate_h264_aac_mp4(&mp4, "1.2");

    let mut handles = Vec::new();
    for idx in 0..4 {
        let path = mp4.clone();
        handles.push(thread::spawn(move || {
            let player = VideoPlayer::open_with_options(
                &path,
                VideoOpenOptions {
                    allow_hw_accel: idx % 2 == 0,
                    enable_audio: true,
                },
            )
            .expect("concurrent open");
            player.set_muted(true);
            assert!(player.current_frame().is_some());
            player.seek_ms(200 + i64::from(idx) * 150);
            player.play();
            thread::sleep(Duration::from_millis(120));
            player.step_frame(1);
            assert!(player.current_frame().is_some());
        }));
    }

    for h in handles {
        h.join().expect("worker joined cleanly");
    }
}
