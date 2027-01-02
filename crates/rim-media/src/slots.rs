use std::fs::File;
use std::io::Read;
use std::path::Path;

pub const MAX_EXTERNAL_SLOTS: u32 = 64;
pub const VIDEO_BAR_H: f32 = 44.0;
pub const VIDEO_BAR_PAD_X: f32 = 14.0;
pub const VIDEO_BTN_W: f32 = 28.0;
pub const VIDEO_BTN_H: f32 = 28.0;
pub const VIDEO_VOL_BAR_W: f32 = 56.0;
pub const VIDEO_CLOCK_POLL_NS: u64 = 100_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExternalSlot(u32);

impl ExternalSlot {
    pub const fn new(num: u32) -> Option<Self> {
        if num >= 1 && num <= MAX_EXTERNAL_SLOTS {
            Some(Self(num))
        } else {
            None
        }
    }

    pub const fn num(self) -> u32 {
        self.0
    }

    pub const fn index(self) -> usize {
        (self.0 - 1) as usize
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ExternalSlotPool {
    used_mask: u64,
}

impl ExternalSlotPool {
    pub const fn new() -> Self {
        Self { used_mask: 0 }
    }

    pub fn allocate(&mut self) -> Option<ExternalSlot> {
        let free = !self.used_mask;
        if free == 0 {
            return None;
        }
        let bit = free.trailing_zeros();
        if bit >= MAX_EXTERNAL_SLOTS {
            return None;
        }
        self.used_mask |= 1u64 << bit;
        ExternalSlot::new(bit + 1)
    }

    pub fn release(&mut self, slot: ExternalSlot) {
        let bit = slot.0 - 1;
        self.used_mask &= !(1u64 << bit);
    }

    pub const fn is_used(&self, slot: ExternalSlot) -> bool {
        (self.used_mask & (1u64 << (slot.0 - 1))) != 0
    }

    pub const fn used_count(&self) -> u32 {
        self.used_mask.count_ones()
    }

    pub const fn available_count(&self) -> u32 {
        MAX_EXTERNAL_SLOTS - self.used_mask.count_ones()
    }

    pub const fn used_mask(&self) -> u64 {
        self.used_mask
    }

    pub fn clear(&mut self) {
        self.used_mask = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VideoHitRegion {
    Canvas,
    PlayPause,
    ScrubBar { bar_x: f32, bar_w: f32 },
    Mute,
    VolumeBar { bar_x: f32, bar_w: f32 },
    Loop,
    BarBg,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoLayoutInput<'a> {
    pub position_ms: i64,
    pub duration_ms: i64,
    pub width: u32,
    pub height: u32,
    pub has_audio: bool,
    pub video_codec: &'a str,
    pub hw_accel_label: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoPaneLayout {
    pub pane_x: f32,
    pub pane_w: f32,
    pub canvas_h: f32,
    pub bar_y: f32,
    pub play_x: f32,
    pub play_w: f32,
    pub time_x: f32,
    pub time_w: f32,
    pub scrub_x: f32,
    pub scrub_w: f32,
    pub show_audio: bool,
    pub mute_x: f32,
    pub mute_w: f32,
    pub show_vol_bar: bool,
    pub vol_x: f32,
    pub vol_w: f32,
    pub loop_x: f32,
    pub loop_w: f32,
    pub show_meta: bool,
    pub meta_x: f32,
    pub meta_w: f32,
}

pub fn format_timecode_ms(ms: i64) -> String {
    let clamped = ms.max(0) as u64;
    let total_s = clamped / 1000;
    let hours = total_s / 3600;
    let mins = (total_s % 3600) / 60;
    let secs = total_s % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

pub fn video_timecode_text(pos_ms: i64, dur_ms: i64) -> String {
    if dur_ms > 0 {
        format!(
            "{} / {}",
            format_timecode_ms(pos_ms),
            format_timecode_ms(dur_ms)
        )
    } else {
        format_timecode_ms(pos_ms)
    }
}

pub fn video_meta_label(
    width: u32,
    height: u32,
    video_codec: &str,
    hw_accel_label: Option<&str>,
) -> String {
    if width == 0 || height == 0 {
        return String::new();
    }
    let accel = hw_accel_label.unwrap_or("SW");
    if video_codec.is_empty() {
        format!("{width}×{height} · {accel}")
    } else {
        format!("{width}×{height} · {video_codec} · {accel}")
    }
}

pub fn video_progress_fraction(pos_ms: i64, dur_ms: i64) -> f32 {
    if dur_ms <= 0 || pos_ms <= 0 {
        return 0.0;
    }
    if pos_ms >= dur_ms {
        return 1.0;
    }
    (pos_ms as f64 / dur_ms as f64) as f32
}

pub fn video_scrub_pos_ms(bar_x: f32, bar_w: f32, click_x: f32, dur_ms: i64) -> i64 {
    if dur_ms <= 0 || bar_w <= 1.0 {
        return 0;
    }
    let frac = ((click_x - bar_x) / bar_w).clamp(0.0, 1.0);
    let target = (frac as f64 * dur_ms as f64) as i64;
    target.clamp(0, dur_ms)
}

pub fn video_volume_from_x(bar_x: f32, bar_w: f32, click_x: f32) -> f32 {
    if bar_w <= 1.0 {
        return 0.0;
    }
    ((click_x - bar_x) / bar_w).clamp(0.0, 1.0)
}

pub fn video_clamp_volume(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

pub fn video_fit_rect(avail_w: f32, avail_h: f32, vid_w: u32, vid_h: u32) -> (f32, f32) {
    if avail_w <= 1.0 || avail_h <= 1.0 || vid_w == 0 || vid_h == 0 {
        return (0.0, 0.0);
    }
    let vw = vid_w as f32;
    let vh = vid_h as f32;
    let scale = (avail_w / vw).min(avail_h / vh);
    let dw = (vw * scale).trunc().max(1.0);
    let dh = (vh * scale).trunc().max(1.0);
    (dw, dh)
}

pub fn compute_video_pane_layout(
    pane_x: f32,
    pane_w: f32,
    body_h: f32,
    input: VideoLayoutInput<'_>,
    chrome_pt: f32,
) -> VideoPaneLayout {
    let canvas_h = if body_h > VIDEO_BAR_H + 1.0 {
        body_h - VIDEO_BAR_H - 1.0
    } else {
        1.0
    };
    let bar_y = canvas_h + 1.0;
    let inner_x = pane_x + VIDEO_BAR_PAD_X;
    let inner_w = (pane_w - VIDEO_BAR_PAD_X * 2.0).max(0.0);

    let play_x = inner_x;
    let play_w = VIDEO_BTN_W;

    let time_pt = if chrome_pt > 12.0 {
        chrome_pt - 1.5
    } else {
        10.5
    };
    let tc_str = video_timecode_text(input.position_ms, input.duration_ms);
    let min_tc_chars = if input.duration_ms >= 3_600_000 {
        17
    } else {
        11
    };
    let tc_chars = tc_str.len().max(min_tc_chars);
    let time_w = (tc_chars as f32 * time_pt * 0.62 + 4.0).trunc();
    let time_x = play_x + play_w + 10.0;

    let left_used = play_w + 10.0 + time_w + 12.0;

    let meta_str = video_meta_label(
        input.width,
        input.height,
        input.video_codec,
        input.hw_accel_label,
    );
    let meta_pt = if chrome_pt > 12.5 {
        chrome_pt - 2.0
    } else {
        10.0
    };
    let meta_w_need = if meta_str.is_empty() {
        0.0
    } else {
        (meta_str.chars().count() as f32 * meta_pt * 0.56 + 8.0).trunc()
    };

    let loop_w = VIDEO_BTN_W;
    let show_audio = input.has_audio;
    let mute_w = if show_audio { VIDEO_BTN_W } else { 0.0 };

    let base_right = loop_w + 10.0 + if show_audio { mute_w + 10.0 } else { 0.0 };
    let vol_extra = if show_audio {
        VIDEO_VOL_BAR_W + 6.0
    } else {
        0.0
    };
    let meta_extra = if meta_w_need > 0.0 {
        meta_w_need + 12.0
    } else {
        0.0
    };

    let min_scrub = 72.0;
    let show_vol_bar = show_audio && inner_w >= left_used + min_scrub + base_right + vol_extra;
    let used_with_vol = base_right + if show_vol_bar { vol_extra } else { 0.0 };
    let show_meta =
        meta_w_need > 0.0 && inner_w >= left_used + min_scrub + used_with_vol + meta_extra;

    let right_used = used_with_vol + if show_meta { meta_extra } else { 0.0 };
    let scrub_x = inner_x + left_used;
    let scrub_w = (inner_w - left_used - right_used).max(24.0);

    let mut cursor = scrub_x + scrub_w + 10.0;
    let mute_x = cursor;
    if show_audio {
        cursor += mute_w;
    }
    let vol_x = cursor + 6.0;
    if show_vol_bar {
        cursor += 6.0 + VIDEO_VOL_BAR_W;
    }
    if show_audio {
        cursor += 10.0;
    }
    let loop_x = cursor;
    cursor += loop_w;
    let meta_x = cursor + 12.0;
    let meta_w = if show_meta { meta_w_need } else { 0.0 };

    VideoPaneLayout {
        pane_x,
        pane_w,
        canvas_h,
        bar_y,
        play_x,
        play_w,
        time_x,
        time_w,
        scrub_x,
        scrub_w,
        show_audio,
        mute_x,
        mute_w,
        show_vol_bar,
        vol_x,
        vol_w: if show_vol_bar { VIDEO_VOL_BAR_W } else { 0.0 },
        loop_x,
        loop_w,
        show_meta,
        meta_x,
        meta_w,
    }
}

pub fn hit_test_video_pane(layout: &VideoPaneLayout, x: f32, y: f32) -> VideoHitRegion {
    if y < layout.canvas_h {
        return VideoHitRegion::Canvas;
    }
    if x >= layout.play_x && x <= layout.play_x + layout.play_w {
        return VideoHitRegion::PlayPause;
    }
    if x >= layout.scrub_x - 4.0 && x <= layout.scrub_x + layout.scrub_w + 4.0 {
        return VideoHitRegion::ScrubBar {
            bar_x: layout.scrub_x,
            bar_w: layout.scrub_w,
        };
    }
    if layout.show_audio && x >= layout.mute_x && x <= layout.mute_x + layout.mute_w {
        return VideoHitRegion::Mute;
    }
    if layout.show_vol_bar && x >= layout.vol_x - 4.0 && x <= layout.vol_x + layout.vol_w + 4.0 {
        return VideoHitRegion::VolumeBar {
            bar_x: layout.vol_x,
            bar_w: layout.vol_w,
        };
    }
    if x >= layout.loop_x && x <= layout.loop_x + layout.loop_w {
        return VideoHitRegion::Loop;
    }
    VideoHitRegion::BarBg
}

pub fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "bmp"
            | "svg"
            | "tga"
            | "tiff"
            | "tif"
            | "qoi"
            | "ppm"
            | "pgm"
            | "pbm"
            | "pnm"
    )
}

pub fn is_video_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "ogv" | "mts" | "m2ts" | "flv" | "wmv"
    )
}

pub fn is_mpeg_ts_video_bytes(data: &[u8]) -> bool {
    if data.len() >= 377 && data[0] == 0x47 && data[188] == 0x47 && data[376] == 0x47 {
        return true;
    }
    data.len() >= 189 && data[0] == 0x47 && data[188] == 0x47 && std::str::from_utf8(data).is_err()
}

pub fn is_video_file(path: &Path) -> bool {
    if is_video_path(path) {
        return true;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if !ext.eq_ignore_ascii_case("ts") {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 564];
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return false,
        }
    }
    is_mpeg_ts_video_bytes(&buf[..filled])
}
