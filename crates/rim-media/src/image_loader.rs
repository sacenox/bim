use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::LazyLock;

use image::codecs::gif::GifDecoder;
use image::{AnimationDecoder, ImageFormat, ImageReader};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{FontdbResolver, Options as UsvgOptions, Resolvers, Tree};

use crate::{MediaError, Result};

pub const MAX_GIF_FRAMES: usize = 240;
pub const MIN_GIF_DELAY_MS: u32 = 20;
pub const DEFAULT_GIF_DELAY_MS: u32 = 100;
pub const IMAGE_ZOOM_MIN: f32 = 0.25;
pub const IMAGE_ZOOM_MAX: f32 = 4.0;
pub const IMAGE_ZOOM_STEP_IN: f32 = 1.25;
pub const IMAGE_ZOOM_STEP_OUT: f32 = 0.8;
pub const IMAGE_WHEEL_ZOOM_IN: f32 = 1.15;
pub const IMAGE_WHEEL_ZOOM_OUT: f32 = 0.87;
pub const MAX_SVG_RASTER_DIM: u32 = 4096;

static SYSTEM_FONTS: LazyLock<FontdbResolver> = LazyLock::new(FontdbResolver::system);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgRasterOptions {
    pub target_width: u32,
    pub target_height: u32,
    pub scale_factor: f32,
}

impl Default for SvgRasterOptions {
    fn default() -> Self {
        Self {
            target_width: 0,
            target_height: 0,
            scale_factor: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageFrame {
    pub pixels: Vec<u8>,
    pub delay_ms: u32,
}

#[derive(Debug, Clone)]
pub struct ImageAsset {
    pub width: u32,
    pub height: u32,
    pub format_label: String,
    pub frames: Vec<ImageFrame>,
    pub frame_idx: usize,
    pub next_frame_ns: u64,
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub scale: f32,
}

impl ImageAsset {
    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    pub fn current_frame(&self) -> Option<&ImageFrame> {
        self.frames
            .get(self.frame_idx)
            .or_else(|| self.frames.first())
    }

    pub fn step_animation(&mut self, now_ns: u64) -> bool {
        if self.frames.len() <= 1 {
            return false;
        }
        if self.frame_idx >= self.frames.len() {
            self.frame_idx = 0;
        }
        if self.next_frame_ns == 0 {
            let delay_ns = u64::from(self.frames[self.frame_idx].delay_ms) * 1_000_000;
            self.next_frame_ns = now_ns.saturating_add(delay_ns);
            return false;
        }
        if now_ns < self.next_frame_ns {
            return false;
        }
        self.frame_idx = (self.frame_idx + 1) % self.frames.len();
        let delay_ns = u64::from(self.frames[self.frame_idx].delay_ms) * 1_000_000;
        self.next_frame_ns = now_ns.saturating_add(delay_ns);
        true
    }

    pub fn next_frame_deadline_ns(&self) -> Option<u64> {
        if self.frames.len() <= 1 || self.next_frame_ns == 0 {
            None
        } else {
            Some(self.next_frame_ns)
        }
    }

    pub fn caption(&self) -> String {
        let pct = (self.zoom * 100.0).round() as u32;
        format!(
            "{}×{} · {} · {pct}%",
            self.width, self.height, self.format_label
        )
    }

    pub fn set_zoom(&mut self, zoom: f32) {
        let clamped = if zoom.is_finite() {
            zoom.clamp(IMAGE_ZOOM_MIN, IMAGE_ZOOM_MAX)
        } else {
            1.0
        };
        self.zoom = clamped;
        if self.zoom <= 1.0 {
            self.pan_x = 0.0;
            self.pan_y = 0.0;
        }
    }

    pub fn zoom_in(&mut self) {
        self.set_zoom(self.zoom * IMAGE_ZOOM_STEP_IN);
    }

    pub fn zoom_out(&mut self) {
        self.set_zoom(self.zoom * IMAGE_ZOOM_STEP_OUT);
    }

    pub fn zoom_wheel(&mut self, delta_lines: f32) {
        if !delta_lines.is_finite() || delta_lines == 0.0 {
            return;
        }
        let factor = if delta_lines > 0.0 {
            IMAGE_WHEEL_ZOOM_IN
        } else {
            IMAGE_WHEEL_ZOOM_OUT
        };
        self.set_zoom(self.zoom * factor);
    }

    pub fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    pub fn pan_by(&mut self, dx: f32, dy: f32, pane_w: f32, pane_h: f32) {
        if self.zoom <= 1.0 {
            self.pan_x = 0.0;
            self.pan_y = 0.0;
            return;
        }
        let base_scale = image_base_scale(pane_w, pane_h, self.width, self.height);
        let draw_w = self.width as f32 * base_scale * self.zoom;
        let draw_h = self.height as f32 * base_scale * self.zoom;
        let (px, py) = clamp_image_pan(
            pane_w,
            pane_h,
            draw_w,
            draw_h,
            self.pan_x + dx,
            self.pan_y + dy,
        );
        self.pan_x = px;
        self.pan_y = py;
    }
}

pub fn image_base_scale(pane_w: f32, pane_h: f32, img_w: u32, img_h: u32) -> f32 {
    if img_w == 0 || img_h == 0 {
        return 1.0;
    }
    let max_w = if pane_w > 64.0 { pane_w - 64.0 } else { 64.0 };
    let max_h = if pane_h > 96.0 { pane_h - 96.0 } else { 64.0 };
    let sx = max_w / img_w as f32;
    let sy = max_h / img_h as f32;
    sx.min(sy).min(1.0)
}

pub fn clamp_image_pan(
    pane_w: f32,
    pane_h: f32,
    draw_w: f32,
    draw_h: f32,
    pan_x: f32,
    pan_y: f32,
) -> (f32, f32) {
    let max_x = ((draw_w - pane_w) * 0.5).max(0.0);
    let max_y = ((draw_h - pane_h) * 0.5).max(0.0);
    let cx = if pan_x.is_finite() {
        pan_x.clamp(-max_x, max_x)
    } else {
        0.0
    };
    let cy = if pan_y.is_finite() {
        pan_y.clamp(-max_y, max_y)
    } else {
        0.0
    };
    (cx, cy)
}

pub fn image_view_rect(
    pane_w: f32,
    pane_h: f32,
    img_w: u32,
    img_h: u32,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
) -> ImageRect {
    if img_w == 0 || img_h == 0 || pane_w <= 0.0 || pane_h <= 0.0 {
        return ImageRect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            scale: 0.0,
        };
    }
    let clamped_zoom = if zoom.is_finite() {
        zoom.clamp(IMAGE_ZOOM_MIN, IMAGE_ZOOM_MAX)
    } else {
        1.0
    };
    let scale = image_base_scale(pane_w, pane_h, img_w, img_h) * clamped_zoom;
    let width = img_w as f32 * scale;
    let height = img_h as f32 * scale;
    let (cx, cy) = if clamped_zoom > 1.0 {
        clamp_image_pan(pane_w, pane_h, width, height, pan_x, pan_y)
    } else {
        (0.0, 0.0)
    };
    let x = (pane_w - width) * 0.5 + cx;
    let y = (pane_h - height) * 0.5 + cy;
    ImageRect {
        x,
        y,
        width,
        height,
        scale,
    }
}

pub fn load_image(path: impl AsRef<Path>) -> Result<ImageAsset> {
    load_image_with_options(path, SvgRasterOptions::default())
}

pub fn load_image_with_options(
    path: impl AsRef<Path>,
    svg_opts: SvgRasterOptions,
) -> Result<ImageAsset> {
    let path = path.as_ref();
    let bytes = fs::read(path)?;
    let ext = path.extension().and_then(|e| e.to_str());
    decode_image_bytes(&bytes, ext, svg_opts)
}

pub fn decode_image_bytes(
    bytes: &[u8],
    ext_hint: Option<&str>,
    svg_opts: SvgRasterOptions,
) -> Result<ImageAsset> {
    let ext_lower = ext_hint.map(str::to_ascii_lowercase);
    if matches!(ext_lower.as_deref(), Some("svg" | "svgz"))
        || (ext_lower.is_none() && looks_like_svg(bytes))
    {
        return rasterize_svg_bytes(bytes, svg_opts);
    }

    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| MediaError::ImageDecode(err.to_string()))?;

    if reader.format().is_none()
        && let Some(ext) = ext_lower.as_deref()
        && let Some(fmt) = ImageFormat::from_extension(ext)
    {
        reader.set_format(fmt);
    }

    let Some(format) = reader.format() else {
        return Err(MediaError::UnsupportedFormat(
            ext_lower.unwrap_or_else(|| "unknown".to_string()),
        ));
    };

    if format == ImageFormat::Gif {
        return decode_gif_bytes(bytes);
    }

    let img = reader
        .decode()
        .map_err(|err| MediaError::ImageDecode(err.to_string()))?;
    let rgba = img.to_rgba8();
    let width = rgba.width();
    let height = rgba.height();
    Ok(ImageAsset {
        width,
        height,
        format_label: format_label(format).to_string(),
        frames: vec![ImageFrame {
            pixels: rgba.into_raw(),
            delay_ms: 0,
        }],
        frame_idx: 0,
        next_frame_ns: 0,
        zoom: 1.0,
        pan_x: 0.0,
        pan_y: 0.0,
    })
}

pub fn rasterize_svg_bytes(bytes: &[u8], opts: SvgRasterOptions) -> Result<ImageAsset> {
    let usvg_opt = UsvgOptions::default();
    let resolvers = Resolvers {
        font: &*SYSTEM_FONTS,
        ..Resolvers::default()
    };
    let tree = Tree::from_data(bytes, &usvg_opt, &resolvers)
        .map_err(|err| MediaError::SvgDecode(err.to_string()))?;

    let size = tree.size();
    let iw = size.width();
    let ih = size.height();
    if iw <= 0.0 || ih <= 0.0 || !iw.is_finite() || !ih.is_finite() {
        return Err(MediaError::SvgDecode(
            "SVG has zero or invalid dimensions".to_string(),
        ));
    }

    let sf = if opts.scale_factor.is_finite() && opts.scale_factor > 0.0 {
        opts.scale_factor
    } else {
        1.0
    };

    let base_scale = match (opts.target_width, opts.target_height) {
        (tw, th) if tw > 0 && th > 0 => ((tw as f32 * sf) / iw).min((th as f32 * sf) / ih),
        (tw, 0) if tw > 0 => (tw as f32 * sf) / iw,
        (0, th) if th > 0 => (th as f32 * sf) / ih,
        _ => sf,
    };

    let mut out_w = (iw * base_scale).round().max(1.0);
    let mut out_h = (ih * base_scale).round().max(1.0);
    let max_dim = MAX_SVG_RASTER_DIM as f32;
    if out_w > max_dim || out_h > max_dim {
        let clamp = (max_dim / out_w).min(max_dim / out_h);
        out_w = (out_w * clamp).round().max(1.0);
        out_h = (out_h * clamp).round().max(1.0);
    }

    let w = out_w as u32;
    let h = out_h as u32;
    let mut pixmap = Pixmap::new(w, h)
        .ok_or_else(|| MediaError::SvgDecode(format!("failed to allocate {w}x{h} pixmap")))?;

    let sx = w as f32 / iw;
    let sy = h as f32 / ih;
    resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());

    let pixels = unpremultiply_rgba(pixmap.data());
    Ok(ImageAsset {
        width: w,
        height: h,
        format_label: "SVG".to_string(),
        frames: vec![ImageFrame {
            pixels,
            delay_ms: 0,
        }],
        frame_idx: 0,
        next_frame_ns: 0,
        zoom: 1.0,
        pan_x: 0.0,
        pan_y: 0.0,
    })
}

fn decode_gif_bytes(bytes: &[u8]) -> Result<ImageAsset> {
    let decoder = GifDecoder::new(Cursor::new(bytes))
        .map_err(|err| MediaError::ImageDecode(err.to_string()))?;
    let mut frames = Vec::new();
    let mut width = 0u32;
    let mut height = 0u32;

    for frame_res in decoder.into_frames().take(MAX_GIF_FRAMES) {
        let frame = frame_res.map_err(|err| MediaError::ImageDecode(err.to_string()))?;
        let (num, den) = frame.delay().numer_denom_ms();
        let raw_ms = num.checked_div(den).unwrap_or(0);
        let delay_ms = if raw_ms < MIN_GIF_DELAY_MS {
            DEFAULT_GIF_DELAY_MS
        } else {
            raw_ms
        };
        let buf = frame.into_buffer();
        width = buf.width();
        height = buf.height();
        frames.push(ImageFrame {
            pixels: buf.into_raw(),
            delay_ms,
        });
    }

    if frames.is_empty() {
        return Err(MediaError::ImageDecode(
            "GIF contains zero frames".to_string(),
        ));
    }

    let format_label = if frames.len() > 1 {
        "GIF (anim)"
    } else {
        "GIF"
    };

    Ok(ImageAsset {
        width,
        height,
        format_label: format_label.to_string(),
        frames,
        frame_idx: 0,
        next_frame_ns: 0,
        zoom: 1.0,
        pan_x: 0.0,
        pan_y: 0.0,
    })
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let prefix = &bytes[..bytes.len().min(512)];
    let Ok(text) = std::str::from_utf8(prefix) else {
        return false;
    };
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"))
}

fn unpremultiply_rgba(premul: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(premul.len());
    for px in premul.as_chunks::<4>().0 {
        let a = px[3];
        if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            out.extend_from_slice(px);
        } else {
            let a32 = u32::from(a);
            let half = a32 / 2;
            let r = ((u32::from(px[0]) * 255 + half) / a32).min(255) as u8;
            let g = ((u32::from(px[1]) * 255 + half) / a32).min(255) as u8;
            let b = ((u32::from(px[2]) * 255 + half) / a32).min(255) as u8;
            out.extend_from_slice(&[r, g, b, a]);
        }
    }
    out
}

fn format_label(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::Gif => "GIF",
        ImageFormat::WebP => "WebP",
        ImageFormat::Bmp => "BMP",
        ImageFormat::Tga => "TGA",
        ImageFormat::Tiff => "TIFF",
        ImageFormat::Qoi => "QOI",
        ImageFormat::Pnm => "PNM",
        _ => "IMG",
    }
}
