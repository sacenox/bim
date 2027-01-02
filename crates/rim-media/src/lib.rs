pub mod audio;
pub mod image_loader;
pub mod slots;
pub mod video;

use std::fmt;

#[derive(Debug)]
pub enum MediaError {
    Io(std::io::Error),
    UnsupportedFormat(String),
    ImageDecode(String),
    SvgDecode(String),
    VideoOpen(String),
    NoVideoStream,
    UnsupportedCodec(String),
    VideoDecode(String),
    SeekFailed(String),
    AudioInit(String),
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::UnsupportedFormat(fmt_name) => write!(f, "unsupported media format: {fmt_name}"),
            Self::ImageDecode(msg) => write!(f, "image decode failed: {msg}"),
            Self::SvgDecode(msg) => write!(f, "SVG rasterization failed: {msg}"),
            Self::VideoOpen(msg) => write!(f, "cannot open video: {msg}"),
            Self::NoVideoStream => write!(f, "no video stream found"),
            Self::UnsupportedCodec(msg) => write!(f, "unsupported codec: {msg}"),
            Self::VideoDecode(msg) => write!(f, "video decode failed: {msg}"),
            Self::SeekFailed(msg) => write!(f, "video seek failed: {msg}"),
            Self::AudioInit(msg) => write!(f, "audio initialization failed: {msg}"),
        }
    }
}

impl std::error::Error for MediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for MediaError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

pub type Result<T> = std::result::Result<T, MediaError>;

pub use audio::{
    AUDIO_CHANNELS, AUDIO_RING_CAPACITY_SAMPLES, AUDIO_SAMPLE_RATE, AudioBackend, AudioRingBuffer,
    AudioSink,
};
pub use image_loader::{
    DEFAULT_GIF_DELAY_MS, IMAGE_WHEEL_ZOOM_IN, IMAGE_WHEEL_ZOOM_OUT, IMAGE_ZOOM_MAX,
    IMAGE_ZOOM_MIN, IMAGE_ZOOM_STEP_IN, IMAGE_ZOOM_STEP_OUT, ImageAsset, ImageFrame, ImageRect,
    MAX_GIF_FRAMES, MAX_SVG_RASTER_DIM, MIN_GIF_DELAY_MS, SvgRasterOptions, clamp_image_pan,
    decode_image_bytes, image_base_scale, image_view_rect, load_image, load_image_with_options,
    rasterize_svg_bytes,
};
pub use slots::{
    ExternalSlot, ExternalSlotPool, MAX_EXTERNAL_SLOTS, VIDEO_BAR_H, VIDEO_BAR_PAD_X, VIDEO_BTN_H,
    VIDEO_BTN_W, VIDEO_CLOCK_POLL_NS, VIDEO_VOL_BAR_W, VideoHitRegion, VideoLayoutInput,
    VideoPaneLayout, compute_video_pane_layout, format_timecode_ms, hit_test_video_pane,
    is_image_path, is_mpeg_ts_video_bytes, is_video_file, is_video_path, video_clamp_volume,
    video_fit_rect, video_meta_label, video_progress_fraction, video_scrub_pos_ms,
    video_timecode_text, video_volume_from_x,
};
pub use video::{
    HwAccel, VideoInfo, VideoOpenOptions, VideoPlayer, YuvColorRange, YuvColorSpace, YuvFormat,
    YuvFrame,
};
