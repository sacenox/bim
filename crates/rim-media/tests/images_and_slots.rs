use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use image::codecs::gif::{GifEncoder, Repeat};
use image::{Delay, Frame, ImageBuffer, ImageFormat, Rgba};
use rim_media::{
    DEFAULT_GIF_DELAY_MS, ExternalSlot, ExternalSlotPool, MAX_EXTERNAL_SLOTS, MAX_GIF_FRAMES,
    SvgRasterOptions, VideoHitRegion, VideoLayoutInput, compute_video_pane_layout,
    decode_image_bytes, format_timecode_ms, hit_test_video_pane, image_base_scale, image_view_rect,
    is_image_path, is_mpeg_ts_video_bytes, is_video_file, is_video_path, load_image,
    rasterize_svg_bytes, video_clamp_volume, video_fit_rect, video_meta_label,
    video_progress_fraction, video_scrub_pos_ms, video_timecode_text, video_volume_from_x,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("rim_media_{prefix}_{pid}_{id}"));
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

fn make_test_rgba(w: u32, h: u32, color: [u8; 4]) -> ImageBuffer<Rgba<u8>, Vec<u8>> {
    ImageBuffer::from_fn(w, h, |x, y| {
        if (x + y) % 2 == 0 {
            Rgba(color)
        } else {
            Rgba([color[0] / 2, color[1] / 2, color[2] / 2, color[3]])
        }
    })
}

#[test]
fn still_image_formats_load_and_report_labels() {
    let dir = TempDir::new("stills");
    let img = make_test_rgba(32, 24, [220, 80, 40, 255]);

    let cases = [
        ("sample.png", ImageFormat::Png, "PNG"),
        ("sample.bmp", ImageFormat::Bmp, "BMP"),
        ("sample.tga", ImageFormat::Tga, "TGA"),
        ("sample.tiff", ImageFormat::Tiff, "TIFF"),
        ("sample.webp", ImageFormat::WebP, "WebP"),
    ];

    for (name, fmt, expected_label) in cases {
        let path = dir.join(name);
        img.save_with_format(&path, fmt).expect("save test image");
        let asset = load_image(&path).expect("load test image");
        assert_eq!(asset.width, 32);
        assert_eq!(asset.height, 24);
        assert_eq!(asset.format_label, expected_label);
        assert!(!asset.is_animated());
        assert_eq!(asset.frames.len(), 1);
        assert_eq!(asset.frames[0].pixels.len(), 32 * 24 * 4);
        assert_eq!(asset.frames[0].delay_ms, 0);
        assert_eq!(asset.caption(), format!("32×24 · {expected_label} · 100%"));
    }

    let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
    let jpg_path = dir.join("sample.jpg");
    rgb.save_with_format(&jpg_path, ImageFormat::Jpeg)
        .expect("save jpeg");
    let jpg_asset = load_image(&jpg_path).expect("load jpeg");
    assert_eq!(jpg_asset.width, 32);
    assert_eq!(jpg_asset.height, 24);
    assert_eq!(jpg_asset.format_label, "JPEG");
}

#[test]
fn animated_gif_decodes_delays_animation_stepping_and_240_frame_cap() {
    let dir = TempDir::new("gif");
    let gif_path = dir.join("anim.gif");
    {
        let file = fs::File::create(&gif_path).expect("create gif");
        let mut enc = GifEncoder::new(file);
        enc.set_repeat(Repeat::Infinite).expect("repeat");
        let f0 = Frame::from_parts(
            make_test_rgba(16, 12, [255, 0, 0, 255]),
            0,
            0,
            Delay::from_numer_denom_ms(10, 1),
        );
        let f1 = Frame::from_parts(
            make_test_rgba(16, 12, [0, 255, 0, 255]),
            0,
            0,
            Delay::from_numer_denom_ms(60, 1),
        );
        let f2 = Frame::from_parts(
            make_test_rgba(16, 12, [0, 0, 255, 255]),
            0,
            0,
            Delay::from_numer_denom_ms(120, 1),
        );
        enc.encode_frames([f0, f1, f2]).expect("encode anim gif");
    }

    let mut asset = load_image(&gif_path).expect("load anim gif");
    assert_eq!(asset.width, 16);
    assert_eq!(asset.height, 12);
    assert_eq!(asset.format_label, "GIF (anim)");
    assert!(asset.is_animated());
    assert_eq!(asset.frames.len(), 3);
    assert_eq!(asset.frames[0].delay_ms, DEFAULT_GIF_DELAY_MS);
    assert_eq!(asset.frames[1].delay_ms, 60);
    assert_eq!(asset.frames[2].delay_ms, 120);

    assert!(!asset.step_animation(1_000_000_000));
    assert_eq!(asset.frame_idx, 0);
    assert!(!asset.step_animation(1_050_000_000));
    assert_eq!(asset.frame_idx, 0);
    assert!(asset.step_animation(1_100_000_000));
    assert_eq!(asset.frame_idx, 1);
    assert!(asset.step_animation(1_160_000_000));
    assert_eq!(asset.frame_idx, 2);
    assert!(asset.step_animation(1_280_000_000));
    assert_eq!(asset.frame_idx, 0);

    let big_gif = dir.join("capped.gif");
    {
        let file = fs::File::create(&big_gif).expect("create big gif");
        let mut enc = GifEncoder::new(file);
        for i in 0..250u8 {
            let f = Frame::from_parts(
                make_test_rgba(4, 4, [i, 100, 200, 255]),
                0,
                0,
                Delay::from_numer_denom_ms(40, 1),
            );
            enc.encode_frame(f).expect("encode frame");
        }
    }
    let capped = load_image(&big_gif).expect("load capped gif");
    assert_eq!(capped.frames.len(), MAX_GIF_FRAMES);
}

#[test]
fn svg_rasterizes_at_hidpi_and_viewport_fit() {
    let svg =
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50">
        <rect x="0" y="0" width="100" height="50" fill="#ff4422"/>
        <rect x="25" y="10" width="50" height="30" fill="#00aa88" fill-opacity="0.5"/>
    </svg>"##;

    let native = rasterize_svg_bytes(svg, SvgRasterOptions::default()).expect("rasterize native");
    assert_eq!(native.width, 100);
    assert_eq!(native.height, 50);
    assert_eq!(native.format_label, "SVG");
    assert_eq!(native.frames[0].pixels[0], 0xff);
    assert_eq!(native.frames[0].pixels[1], 0x44);
    assert_eq!(native.frames[0].pixels[2], 0x22);
    assert_eq!(native.frames[0].pixels[3], 0xff);

    let hidpi = rasterize_svg_bytes(
        svg,
        SvgRasterOptions {
            target_width: 400,
            target_height: 400,
            scale_factor: 2.0,
        },
    )
    .expect("rasterize hidpi");
    assert_eq!(hidpi.width, 800);
    assert_eq!(hidpi.height, 400);
    assert_eq!(hidpi.frames[0].pixels.len(), 800 * 400 * 4);

    let guessed = decode_image_bytes(svg, None, SvgRasterOptions::default()).expect("sniff svg");
    assert_eq!(guessed.format_label, "SVG");
    assert_eq!(guessed.width, 100);
    assert_eq!(guessed.height, 50);

    let err = rasterize_svg_bytes(b"not an svg", SvgRasterOptions::default());
    assert!(err.is_err());
}

#[test]
fn image_zoom_and_pan_geometry_matches_spec() {
    assert!((image_base_scale(1000.0, 800.0, 200, 100) - 1.0).abs() < 1e-5);
    assert!((image_base_scale(1064.0, 1096.0, 2000, 1000) - 0.5).abs() < 1e-5);

    let rect_fit = image_view_rect(1000.0, 800.0, 200, 100, 1.0, 50.0, 50.0);
    assert_eq!(rect_fit.width, 200.0);
    assert_eq!(rect_fit.height, 100.0);
    assert_eq!(rect_fit.x, 400.0);
    assert_eq!(rect_fit.y, 350.0);

    let mut asset = decode_image_bytes(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="600"><rect width="800" height="600" fill="#123456"/></svg>"##,
        Some("svg"),
        SvgRasterOptions::default(),
    )
    .expect("load");

    asset.pan_by(100.0, 100.0, 500.0, 400.0);
    assert_eq!(asset.pan_x, 0.0);
    assert_eq!(asset.pan_y, 0.0);

    asset.set_zoom(3.0);
    assert_eq!(asset.zoom, 3.0);
    asset.pan_by(10_000.0, -10_000.0, 500.0, 400.0);
    assert!(asset.pan_x > 0.0);
    assert!(asset.pan_y < 0.0);

    asset.zoom_in();
    assert_eq!(asset.zoom, 3.75);
    asset.zoom_in();
    assert_eq!(asset.zoom, 4.0);
    asset.zoom_wheel(-1.0);
    assert!((asset.zoom - 3.48).abs() < 0.01);

    asset.reset_view();
    assert_eq!(asset.zoom, 1.0);
    assert_eq!(asset.pan_x, 0.0);
    assert_eq!(asset.pan_y, 0.0);
}

#[test]
fn external_slot_pool_allocates_1_to_64_refuses_65th_and_reuses_freed() {
    assert!(ExternalSlot::new(0).is_none());
    assert!(ExternalSlot::new(65).is_none());
    assert_eq!(ExternalSlot::new(1).unwrap().index(), 0);
    assert_eq!(ExternalSlot::new(64).unwrap().index(), 63);

    let mut pool = ExternalSlotPool::new();
    assert_eq!(pool.used_count(), 0);
    assert_eq!(pool.available_count(), MAX_EXTERNAL_SLOTS);

    let mut slots = Vec::new();
    for expected in 1..=MAX_EXTERNAL_SLOTS {
        let slot = pool.allocate().expect("allocate slot");
        assert_eq!(slot.num(), expected);
        assert!(pool.is_used(slot));
        slots.push(slot);
    }
    assert_eq!(pool.used_count(), 64);
    assert_eq!(pool.available_count(), 0);
    assert!(pool.allocate().is_none());

    pool.release(slots[16]);
    pool.release(slots[2]);
    assert!(!pool.is_used(slots[16]));
    assert!(!pool.is_used(slots[2]));
    assert_eq!(pool.used_count(), 62);

    assert_eq!(pool.allocate().unwrap().num(), 3);
    assert_eq!(pool.allocate().unwrap().num(), 17);
    assert!(pool.allocate().is_none());

    for slot in slots {
        pool.release(slot);
    }
    assert_eq!(pool.used_count(), 0);
}

#[test]
fn video_transport_layout_hit_testing_and_timecode_helpers() {
    assert_eq!(format_timecode_ms(-500), "0:00");
    assert_eq!(format_timecode_ms(0), "0:00");
    assert_eq!(format_timecode_ms(12_400), "0:12");
    assert_eq!(format_timecode_ms(105_000), "1:45");
    assert_eq!(format_timecode_ms(3_725_000), "1:02:05");
    assert_eq!(video_timecode_text(12_000, 105_000), "0:12 / 1:45");
    assert_eq!(video_timecode_text(5_000, 0), "0:05");

    assert_eq!(
        video_meta_label(1920, 1080, "h264", Some("VA-API")),
        "1920×1080 · h264 · VA-API"
    );
    assert_eq!(
        video_meta_label(1920, 1080, "h264", None),
        "1920×1080 · h264 · SW"
    );

    assert_eq!(video_progress_fraction(0, 10_000), 0.0);
    assert_eq!(video_progress_fraction(5_000, 10_000), 0.5);
    assert_eq!(video_progress_fraction(15_000, 10_000), 1.0);
    assert_eq!(video_scrub_pos_ms(100.0, 200.0, 200.0, 10_000), 5_000);
    assert_eq!(video_scrub_pos_ms(100.0, 200.0, 350.0, 10_000), 10_000);
    assert_eq!(video_volume_from_x(10.0, 100.0, 60.0), 0.5);
    assert_eq!(video_clamp_volume(-0.2), 0.0);
    assert_eq!(video_clamp_volume(1.5), 1.0);
    assert_eq!(video_clamp_volume(f32::NAN), 0.0);
    assert_eq!(video_fit_rect(800.0, 600.0, 1920, 1080), (800.0, 450.0));
    assert_eq!(video_fit_rect(400.0, 600.0, 1080, 1920), (337.0, 600.0));

    let wide = compute_video_pane_layout(
        0.0,
        960.0,
        600.0,
        VideoLayoutInput {
            position_ms: 12_000,
            duration_ms: 105_000,
            width: 1920,
            height: 1080,
            has_audio: true,
            video_codec: "h264",
            hw_accel_label: Some("VA-API"),
        },
        13.0,
    );
    assert!(wide.show_audio);
    assert!(wide.show_vol_bar);
    assert!(wide.show_meta);
    assert_eq!(
        hit_test_video_pane(&wide, 200.0, 100.0),
        VideoHitRegion::Canvas
    );
    assert_eq!(
        hit_test_video_pane(&wide, wide.play_x + 4.0, wide.bar_y + 10.0),
        VideoHitRegion::PlayPause
    );
    assert_eq!(
        hit_test_video_pane(&wide, wide.scrub_x - 2.0, wide.bar_y + 10.0),
        VideoHitRegion::ScrubBar {
            bar_x: wide.scrub_x,
            bar_w: wide.scrub_w,
        }
    );
    assert_eq!(
        hit_test_video_pane(&wide, wide.mute_x + 4.0, wide.bar_y + 10.0),
        VideoHitRegion::Mute
    );
    assert_eq!(
        hit_test_video_pane(&wide, wide.vol_x + 10.0, wide.bar_y + 10.0),
        VideoHitRegion::VolumeBar {
            bar_x: wide.vol_x,
            bar_w: wide.vol_w,
        }
    );
    assert_eq!(
        hit_test_video_pane(&wide, wide.loop_x + 4.0, wide.bar_y + 10.0),
        VideoHitRegion::Loop
    );

    let narrow = compute_video_pane_layout(
        0.0,
        300.0,
        400.0,
        VideoLayoutInput {
            position_ms: 0,
            duration_ms: 60_000,
            width: 1920,
            height: 1080,
            has_audio: true,
            video_codec: "h264",
            hw_accel_label: Some("VA-API"),
        },
        13.0,
    );
    assert!(!narrow.show_meta);
    assert!(!narrow.show_vol_bar);
}

#[test]
fn media_path_detection_and_mpeg_ts_sniffing() {
    assert!(is_image_path(Path::new("photo.PNG")));
    assert!(is_image_path(Path::new("icon.svg")));
    assert!(!is_image_path(Path::new("clip.mp4")));

    assert!(is_video_path(Path::new("demo.mp4")));
    assert!(is_video_path(Path::new("CLIP.MKV")));
    assert!(is_video_path(Path::new("stream.m2ts")));
    assert!(!is_video_path(Path::new("app.ts")));

    assert!(!is_mpeg_ts_video_bytes(b"export const x: number = 42;\n"));
    let mut pkt = vec![0u8; 400];
    pkt[0] = 0x47;
    pkt[188] = 0x47;
    pkt[376] = 0x47;
    assert!(is_mpeg_ts_video_bytes(&pkt));

    let dir = TempDir::new("ts_sniff");
    let ts_src = dir.join("app.ts");
    fs::write(&ts_src, "export function hi(): string { return 'hi'; }\n").expect("write ts");
    let ts_vid = dir.join("broadcast.ts");
    fs::write(&ts_vid, &pkt).expect("write mpeg-ts");
    assert!(!is_video_file(&ts_src));
    assert!(is_video_file(&ts_vid));
}
