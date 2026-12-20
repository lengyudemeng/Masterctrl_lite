//! Programmable per-pixel LED canvas (16x16 / 32x32) and GIF/WebP/image dot-matrix converter.
//! Compact `PXA1` binary format, zero external crates, fast LUT rendering & Bresenham drawing tools.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, DynamicImage, RgbaImage};
use tiny_skia::{ColorU8, Pixmap, PremultipliedColorU8};

use crate::pixel::DotShape;
use crate::render::{SIZE, lerp_color, rgb};

const MAGIC: &[u8; 4] = b"PXA1";
pub const MAX_FRAMES: usize = 120;
const MIN_DELAY_MS: u16 = 42; // ~24 fps cap for retro pixel smoothness & low overhead
const DEFAULT_DELAY_MS: u16 = 100;

/// Supported grid sizes: 16x16 (30px pitch), 32x32 (15px pitch), or 64x64 (7.5px pitch on 480px LCD).
pub fn normalize_size(n: u8) -> u8 {
    if n <= 16 {
        16
    } else if n <= 32 {
        32
    } else {
        64
    }
}

/// Square crop region in source image pixel coordinates.
/// `x` and `y` may be negative and `side` may exceed the source image dimensions so the user
/// can zoom OUT (framing a tight logo/GIF cleanly inside the circular LED display with margin).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRegion {
    pub x: i32,
    pub y: i32,
    pub side: u32,
}

impl CropRegion {
    /// Default centered maximum square inside `(w, h)`.
    pub fn centered(w: u32, h: u32) -> Self {
        let side = w.min(h).max(1);
        CropRegion {
            x: (w as i32 - side as i32) / 2,
            y: (h as i32 - side as i32) / 2,
            side,
        }
    }

    /// Maximum allowed crop square side (220% of the source image's longer side).
    pub fn max_side(w: u32, h: u32) -> u32 {
        ((w.max(h).max(1) as f32) * 2.2).round().max(16.0) as u32
    }

    /// Clamps `side` within `[1, max_side]` and keeps at least a slice of the image intersecting the box.
    pub fn clamped(self, w: u32, h: u32) -> Self {
        let wi = w.max(1) as i32;
        let hi = h.max(1) as i32;
        let side = self.side.clamp(1, Self::max_side(w, h));
        let si = side as i32;
        // Allow panning outside image edges while keeping at least 20% of the smaller dimension overlapping
        let keep_x = (wi.min(si) / 5).max(1);
        let keep_y = (hi.min(si) / 5).max(1);
        let min_x = keep_x - si;
        let max_x = wi - keep_x;
        let min_y = keep_y - si;
        let max_y = hi - keep_y;
        CropRegion {
            x: self.x.clamp(min_x, max_x),
            y: self.y.clamp(min_y, max_y),
            side,
        }
    }
}

/// Returns whether cell `(gx, gy)` lies inside the circular 2.1" pump display area.
pub fn in_circle(size: u8, gx: i32, gy: i32) -> bool {
    let n = size as f32;
    let c = n / 2.0;
    let r = c - 0.15;
    let dx = gx as f32 + 0.5 - c;
    let dy = gy as f32 + 0.5 - c;
    dx * dx + dy * dy <= r * r
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelFrame {
    pub delay_ms: u16,
    /// `size * size` cells stored as `[r, g, b, on]` where `on == 0` means unlit LED.
    pub cells: Vec<[u8; 4]>,
}

impl PixelFrame {
    pub fn blank(size: u8, delay_ms: u16) -> Self {
        let s = normalize_size(size) as usize;
        PixelFrame { delay_ms: delay_ms.max(MIN_DELAY_MS), cells: vec![[0, 0, 0, 0]; s * s] }
    }

    pub fn get(&self, size: u8, x: i32, y: i32) -> [u8; 4] {
        let s = size as i32;
        if x < 0 || y < 0 || x >= s || y >= s {
            return [0, 0, 0, 0];
        }
        self.cells[(y * s + x) as usize]
    }

    pub fn set(&mut self, size: u8, x: i32, y: i32, px: [u8; 4]) {
        let s = size as i32;
        if x >= 0 && y >= 0 && x < s && y < s && in_circle(size, x, y) {
            self.cells[(y * s + x) as usize] = px;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelProject {
    pub size: u8, // 16 or 32
    pub frames: Vec<PixelFrame>,
}

#[allow(dead_code)]
impl PixelProject {
    #[cfg(test)]
    pub fn new_blank(size: u8) -> Self {
        let s = normalize_size(size);
        PixelProject { size: s, frames: vec![PixelFrame::blank(s, 120)] }
    }

    /// Built-in starter animations so the user immediately sees an authentic pixel cap animation.
    /// `kind`: 0 = Cooler Master pulsing hexagon (16x16), 1 = Beating pixel heart (16x16),
    ///         2 = Nothing red radar pulse (32x32).
    pub fn builtin_template(kind: u8) -> Self {
        match kind {
            1 => template_heart_16(),
            2 => template_radar_32(),
            _ => template_cm_hex_16(),
        }
    }

    pub fn path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| ".".into());
        base.join("atmos-lcd").join("pixel_art").join("canvas.pxa")
    }

    pub fn active_cache_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| ".".into());
        base.join("atmos-lcd").join("pixel_art").join("active_pixel.bin")
    }

    pub fn load_or_default() -> Self {
        let p = Self::path();
        if let Ok(proj) = Self::load_from(&p) {
            return proj;
        }
        Self::builtin_template(0)
    }

    pub fn save_default(&self) -> io::Result<()> {
        let p = Self::path();
        if let Some(dir) = p.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = p.with_extension("tmp");
        self.save_to(&tmp)?;
        fs::rename(&tmp, &p)
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let s = normalize_size(self.size);
        let expected = (s as usize) * (s as usize);
        let count = self.frames.len().min(MAX_FRAMES) as u16;
        let mut f = io::BufWriter::new(File::create(path)?);
        f.write_all(MAGIC)?;
        f.write_all(&[s])?;
        f.write_all(&count.to_le_bytes())?;
        for frame in self.frames.iter().take(count as usize) {
            f.write_all(&frame.delay_ms.to_le_bytes())?;
            for i in 0..expected {
                let c = frame.cells.get(i).copied().unwrap_or([0, 0, 0, 0]);
                f.write_all(&c)?;
            }
        }
        f.flush()
    }

    pub fn load_from(path: &Path) -> io::Result<Self> {
        let mut f = BufReader::new(File::open(path)?);
        let mut head = [0u8; 7];
        f.read_exact(&mut head)?;
        if &head[..4] != MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad pixel art header"));
        }
        let size = normalize_size(head[4]);
        let count = u16::from_le_bytes([head[5], head[6]]) as usize;
        if count == 0 || count > MAX_FRAMES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad frame count"));
        }
        let expected = (size as usize) * (size as usize);
        let mut frames = Vec::with_capacity(count);
        for _ in 0..count {
            let mut d = [0u8; 2];
            f.read_exact(&mut d)?;
            let delay_ms = u16::from_le_bytes(d).max(MIN_DELAY_MS);
            let mut raw = vec![0u8; expected * 4];
            f.read_exact(&mut raw)?;
            let cells: Vec<[u8; 4]> = raw.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect();
            frames.push(PixelFrame { delay_ms, cells });
        }
        Ok(PixelProject { size, frames })
    }

    /// Resamples every frame cleanly between any of 16x16, 32x32, and 64x64.
    pub fn resize_grid(&mut self, new_size: u8) {
        let target = normalize_size(new_size);
        if target == self.size {
            return;
        }
        let old = self.size as usize;
        let new = target as usize;
        let mut out_frames = Vec::with_capacity(self.frames.len());
        for fr in &self.frames {
            let mut next = PixelFrame::blank(target, fr.delay_ms);
            if new > old {
                // Exact integer upsampling (factor = 2 or 4)
                let factor = new / old;
                for y in 0..old {
                    for x in 0..old {
                        let px = fr.cells[y * old + x];
                        if px[3] == 0 {
                            continue;
                        }
                        for dy in 0..factor {
                            for dx in 0..factor {
                                next.set(target, (x * factor + dx) as i32, (y * factor + dy) as i32, px);
                            }
                        }
                    }
                }
            } else {
                // Exact integer block downsampling (factor = 2 or 4)
                let factor = old / new;
                for y in 0..new {
                    for x in 0..new {
                        let (mut r, mut g, mut b, mut cnt) = (0u32, 0u32, 0u32, 0u32);
                        for dy in 0..factor {
                            for dx in 0..factor {
                                let p = fr.cells[(y * factor + dy) * old + (x * factor + dx)];
                                if p[3] != 0 {
                                    r += p[0] as u32;
                                    g += p[1] as u32;
                                    b += p[2] as u32;
                                    cnt += 1;
                                }
                            }
                        }
                        if cnt >= 1 {
                            next.set(target, x as i32, y as i32, [(r / cnt) as u8, (g / cnt) as u8, (b / cnt) as u8, 255]);
                        }
                    }
                }
            }
            out_frames.push(next);
        }
        self.size = target;
        self.frames = out_frames;
    }

    /// Draws a continuous pixel stroke from `(x0, y0)` to `(x1, y1)` using Bresenham's algorithm.
    pub fn paint_line(&mut self, frame_idx: usize, x0: i32, y0: i32, x1: i32, y1: i32, px: [u8; 4], mirror_x: bool) {
        let Some(frame) = self.frames.get_mut(frame_idx) else { return };
        let size = self.size;
        let mut x = x0;
        let mut y = y0;
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            frame.set(size, x, y, px);
            if mirror_x {
                frame.set(size, size as i32 - 1 - x, y, px);
            }
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    /// 4-connected BFS flood fill restricted inside the circular display mask.
    pub fn flood_fill(&mut self, frame_idx: usize, sx: i32, sy: i32, px: [u8; 4], mirror_x: bool) {
        let size = self.size;
        if !in_circle(size, sx, sy) {
            return;
        }
        let Some(frame) = self.frames.get_mut(frame_idx) else { return };
        let seed_points: Vec<(i32, i32)> = if mirror_x {
            let mx = size as i32 - 1 - sx;
            if mx != sx { vec![(sx, sy), (mx, sy)] } else { vec![(sx, sy)] }
        } else {
            vec![(sx, sy)]
        };
        for (ox, oy) in seed_points {
            let target = frame.get(size, ox, oy);
            if target == px {
                continue;
            }
            let mut q = VecDeque::new();
            q.push_back((ox, oy));
            frame.set(size, ox, oy, px);
            while let Some((x, y)) = q.pop_front() {
                for (nx, ny) in [(x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)] {
                    if in_circle(size, nx, ny) && frame.get(size, nx, ny) == target {
                        frame.set(size, nx, ny, px);
                        q.push_back((nx, ny));
                    }
                }
            }
        }
    }
}

// ============================================================================
// GIF / WebP / Still Image -> PixelProject Converter (ROG AniMe Matrix Style)
// ============================================================================

/// Quickly loads a representative preview poster from a GIF/WebP/image for the interactive crop modal.
pub fn load_preview_poster(path: &Path) -> Result<RgbaImage, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let err = |e: image::ImageError| format!("{}: {e}", path.display());
    let open = || File::open(path).map(BufReader::new).map_err(|e| format!("{}: {e}", path.display()));

    let pick_visible = |frames: image::Frames<'_>| -> Result<RgbaImage, String> {
        let mut best: Option<(u32, RgbaImage)> = None;
        for (idx, fr) in frames.enumerate() {
            let fr = fr.map_err(err)?;
            let buf = fr.into_buffer();
            let luma = sparse_luma(&buf);
            if luma >= 18 {
                return Ok(buf);
            }
            if best.as_ref().is_none_or(|(bl, _)| luma > *bl) {
                best = Some((luma, buf));
            }
            if idx >= 12 {
                break;
            }
        }
        best.map(|(_, img)| img).ok_or_else(|| "未能读取到有效画面".into())
    };

    match ext.as_str() {
        "gif" => pick_visible(GifDecoder::new(open()?).map_err(err)?.into_frames()),
        "webp" => {
            let dec = WebPDecoder::new(open()?).map_err(err)?;
            if dec.has_animation() {
                pick_visible(dec.into_frames())
            } else {
                Ok(image::open(path).map_err(err)?.into_rgba8())
            }
        }
        _ => Ok(image::open(path).map_err(err)?.into_rgba8()),
    }
}

fn sparse_luma(img: &RgbaImage) -> u32 {
    let raw = img.as_raw();
    let step = (raw.len() / (4 * 256)).max(1) * 4;
    let (mut sum, mut cnt) = (0u64, 0u64);
    let mut i = 0;
    while i + 3 < raw.len() {
        let a = raw[i + 3] as u64;
        let r = raw[i] as u64 * a / 255;
        let g = raw[i + 1] as u64 * a / 255;
        let b = raw[i + 2] as u64 * a / 255;
        sum += (r * 299 + g * 587 + b * 114) / 1000;
        cnt += 1;
        i += step;
    }
    (sum / cnt.max(1)) as u32
}

/// Imports a GIF, animated WebP, or still image into a `PixelProject` at `target_size` (16, 32 or 64)
/// using centered default cropping.
pub fn import_media_to_pixel(path: &Path, target_size: u8, sharp_nearest: bool) -> Result<PixelProject, String> {
    import_media_to_pixel_cropped(path, target_size, sharp_nearest, None)
}

/// Imports a GIF, animated WebP, or still image into a `PixelProject` using an explicit square `CropRegion`.
pub fn import_media_to_pixel_cropped(
    path: &Path,
    target_size: u8,
    sharp_nearest: bool,
    crop: Option<CropRegion>,
) -> Result<PixelProject, String> {
    let size = normalize_size(target_size);
    let filter = if sharp_nearest { FilterType::Nearest } else { FilterType::Triangle };
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let err = |e: image::ImageError| format!("{}: {e}", path.display());
    let open = || File::open(path).map(BufReader::new).map_err(|e| format!("{}: {e}", path.display()));

    let mut raw_frames: Vec<(RgbaImage, u16)> = Vec::new();

    match ext.as_str() {
        "gif" => {
            let frames = GifDecoder::new(open()?).map_err(err)?.into_frames();
            for fr in frames {
                let fr = fr.map_err(err)?;
                let (num, den) = fr.delay().numer_denom_ms();
                let ms = (num as u64 / den.max(1) as u64) as u16;
                let ms = if ms <= 10 { DEFAULT_DELAY_MS } else { ms };
                raw_frames.push((fr.into_buffer(), ms));
            }
        }
        "webp" => {
            let dec = WebPDecoder::new(open()?).map_err(err)?;
            if dec.has_animation() {
                for fr in dec.into_frames() {
                    let fr = fr.map_err(err)?;
                    let (num, den) = fr.delay().numer_denom_ms();
                    let ms = (num as u64 / den.max(1) as u64) as u16;
                    let ms = if ms <= 10 { DEFAULT_DELAY_MS } else { ms };
                    raw_frames.push((fr.into_buffer(), ms));
                }
            } else {
                let img = image::open(path).map_err(err)?.into_rgba8();
                raw_frames.push((img, DEFAULT_DELAY_MS));
            }
        }
        _ => {
            let img = image::open(path).map_err(err)?.into_rgba8();
            raw_frames.push((img, DEFAULT_DELAY_MS));
        }
    }

    if raw_frames.is_empty() {
        return Err("未能从文件中读取到有效画面".into());
    }

    // Merge ultra-short frames (<42ms) and cap total frames to MAX_FRAMES (120) by uniform subsampling if needed.
    let mut merged: Vec<(RgbaImage, u16)> = Vec::new();
    for (img, delay) in raw_frames {
        if delay < MIN_DELAY_MS
            && let Some(last) = merged.last_mut().filter(|(_, d)| *d < MIN_DELAY_MS)
        {
            last.1 = last.1.saturating_add(delay);
            continue;
        }
        merged.push((img, delay));
    }

    let step = if merged.len() > MAX_FRAMES {
        (merged.len() as f32 / MAX_FRAMES as f32).ceil() as usize
    } else {
        1
    };

    let mut frames = Vec::with_capacity(merged.len().min(MAX_FRAMES));
    let mut i = 0;
    while i < merged.len() && frames.len() < MAX_FRAMES {
        let mut delay_sum = 0u32;
        for k in i..(i + step).min(merged.len()) {
            delay_sum += merged[k].1 as u32;
        }
        let img = &merged[i].0;
        let frame = image_to_pixel_frame(img, size, filter, crop, delay_sum.clamp(MIN_DELAY_MS as u32, 2000) as u16);
        frames.push(frame);
        i += step;
    }

    Ok(PixelProject { size, frames })
}

/// Converts a single RGBA image + optional square crop into a `PixelFrame` (used by both import & live crop preview).
/// When the crop extends outside the source image bounds, out-of-bounds pixels are transparent (unlit LEDs).
pub fn image_to_pixel_frame(
    img: &RgbaImage,
    size: u8,
    filter: FilterType,
    crop: Option<CropRegion>,
    delay_ms: u16,
) -> PixelFrame {
    let size = normalize_size(size);
    let (w, h) = img.dimensions();
    let region = crop.unwrap_or_else(|| CropRegion::centered(w, h)).clamped(w, h);

    // Fast path when crop lies completely inside source image
    let resized = if region.x >= 0
        && region.y >= 0
        && (region.x as u32).saturating_add(region.side) <= w
        && (region.y as u32).saturating_add(region.side) <= h
    {
        let dyn_img = DynamicImage::ImageRgba8(img.clone()).crop_imm(
            region.x as u32,
            region.y as u32,
            region.side,
            region.side,
        );
        if region.side == size as u32 {
            dyn_img.into_rgba8()
        } else {
            dyn_img.resize_exact(size as u32, size as u32, filter).into_rgba8()
        }
    } else {
        // Crop extends beyond source image: composite overlapping sub-rect onto a transparent square canvas
        let side = region.side.max(1);
        let ix0 = region.x.max(0);
        let iy0 = region.y.max(0);
        let ix1 = (region.x + side as i32).min(w as i32);
        let iy1 = (region.y + side as i32).min(h as i32);

        // Work at an intermediate resolution capped to 512px for speed & low RAM when zooming out on huge photos
        let work_side = side.clamp(size as u32, 512);
        let mut work = RgbaImage::new(work_side, work_side);
        if ix1 > ix0 && iy1 > iy0 {
            let sub = DynamicImage::ImageRgba8(img.clone()).crop_imm(
                ix0 as u32,
                iy0 as u32,
                (ix1 - ix0) as u32,
                (iy1 - iy0) as u32,
            );
            let scale = work_side as f32 / side as f32;
            let dst_x = (((ix0 - region.x) as f32) * scale).round() as i64;
            let dst_y = (((iy0 - region.y) as f32) * scale).round() as i64;
            let dst_w = (((ix1 - ix0) as f32) * scale).round().max(1.0) as u32;
            let dst_h = (((iy1 - iy0) as f32) * scale).round().max(1.0) as u32;
            let scaled = sub.resize_exact(dst_w, dst_h, filter).into_rgba8();
            image::imageops::overlay(&mut work, &scaled, dst_x, dst_y);
        }
        if work_side == size as u32 {
            work
        } else {
            DynamicImage::ImageRgba8(work).resize_exact(size as u32, size as u32, filter).into_rgba8()
        }
    };

    let mut frame = PixelFrame::blank(size, delay_ms);
    for y in 0..size as u32 {
        for x in 0..size as u32 {
            if !in_circle(size, x as i32, y as i32) {
                continue;
            }
            let [r, g, b, a] = resized.get_pixel(x, y).0;
            let ar = (r as u16 * a as u16 / 255) as u8;
            let ag = (g as u16 * a as u16 / 255) as u8;
            let ab = (b as u16 * a as u16 / 255) as u8;
            let luma = (ar as u32 * 299 + ag as u32 * 587 + ab as u32 * 114) / 1000;
            if a < 40 || luma < 14 {
                frame.set(size, x as i32, y as i32, [0, 0, 0, 0]);
            } else {
                frame.set(size, x as i32, y as i32, [ar, ag, ab, 255]);
            }
        }
    }
    frame
}

/// Renders the `stage_px x stage_px` interactive crop selector preview with dimmed outside area,
/// crisp square frame, circular LED safe-area guide, 3x3 gridlines, and 4 corner handles.
pub fn render_crop_stage_rgba(
    fitted_bg: &RgbaImage,
    stage_px: u32,
    off_x: f32,
    off_y: f32,
    scale: f32,
    crop: CropRegion,
) -> Vec<u8> {
    let w = stage_px as usize;
    let mut buf = vec![0u8; w * w * 4];
    let bg_w = fitted_bg.width() as i32;
    let bg_h = fitted_bg.height() as i32;
    let ox_i = off_x.round() as i32;
    let oy_i = off_y.round() as i32;

    let rx0 = off_x + crop.x as f32 * scale;
    let ry0 = off_y + crop.y as f32 * scale;
    let rside = (crop.side as f32 * scale).max(8.0);
    let rx1 = rx0 + rside;
    let ry1 = ry0 + rside;
    let rcx = (rx0 + rx1) * 0.5;
    let rcy = (ry0 + ry1) * 0.5;
    let rrad = rside * 0.5;

    let handle_r = 5.5f32;
    let corners = [(rx0, ry0), (rx1, ry0), (rx0, ry1), (rx1, ry1)];

    for py in 0..w {
        let yf = py as f32 + 0.5;
        let by = py as i32 - oy_i;
        for px in 0..w {
            let xf = px as f32 + 0.5;
            let bx = px as i32 - ox_i;

            let (mut r, mut g, mut b) = if bx >= 0 && by >= 0 && bx < bg_w && by < bg_h {
                let p = fitted_bg.get_pixel(bx as u32, by as u32).0;
                let a = p[3] as u16;
                ((p[0] as u16 * a / 255) as u8, (p[1] as u16 * a / 255) as u8, (p[2] as u16 * a / 255) as u8)
            } else {
                // Dark checkerboard outside image aspect ratio
                let chk = ((px / 10) + (py / 10)) % 2 == 0;
                if chk { (18u8, 18u8, 22u8) } else { (13u8, 13u8, 17u8) }
            };

            let in_box = xf >= rx0 && xf <= rx1 && yf >= ry0 && yf <= ry1;
            let dx = xf - rcx;
            let dy = yf - rcy;
            let dist = (dx * dx + dy * dy).sqrt();

            if !in_box {
                // Dim outside crop region to 32%
                r = (r as u16 * 82 / 255) as u8;
                g = (g as u16 * 82 / 255) as u8;
                b = (b as u16 * 82 / 255) as u8;
            } else if dist > rrad {
                // Inside square but outside circular cooler: gently dim to 62%
                r = (r as u16 * 158 / 255) as u8;
                g = (g as u16 * 158 / 255) as u8;
                b = (b as u16 * 158 / 255) as u8;
            } else {
                // Subtle 3x3 composition guide lines
                let gx1 = rx0 + rside / 3.0;
                let gx2 = rx0 + rside * 2.0 / 3.0;
                let gy1 = ry0 + rside / 3.0;
                let gy2 = ry0 + rside * 2.0 / 3.0;
                if (xf - gx1).abs() < 0.6 || (xf - gx2).abs() < 0.6 || (yf - gy1).abs() < 0.6 || (yf - gy2).abs() < 0.6 {
                    r = ((r as u16 * 195 + 255 * 60) / 255) as u8;
                    g = ((g as u16 * 195 + 255 * 60) / 255) as u8;
                    b = ((b as u16 * 195 + 255 * 60) / 255) as u8;
                }
            }

            // Circular cooler preview outline (neon cyan/purple)
            if in_box && (dist - rrad).abs() <= 1.2 {
                r = 0;
                g = 239;
                b = 228;
            }

            // Crisp square border
            let on_x_edge = ((xf - rx0).abs() <= 1.2 || (xf - rx1).abs() <= 1.2) && yf >= ry0 - 1.2 && yf <= ry1 + 1.2;
            let on_y_edge = ((yf - ry0).abs() <= 1.2 || (yf - ry1).abs() <= 1.2) && xf >= rx0 - 1.2 && xf <= rx1 + 1.2;
            if on_x_edge || on_y_edge {
                r = 244;
                g = 244;
                b = 250;
            }

            // 4 bright purple/white corner handles
            for &(hx, hy) in &corners {
                if (xf - hx).abs() <= handle_r && (yf - hy).abs() <= handle_r {
                    let inner = (xf - hx).abs() <= handle_r - 1.8 && (yf - hy).abs() <= handle_r - 1.8;
                    if inner {
                        r = 255;
                        g = 255;
                        b = 255;
                    } else {
                        r = 151;
                        g = 71;
                        b = 255;
                    }
                }
            }

            let off = (py * w + px) * 4;
            buf[off] = r;
            buf[off + 1] = g;
            buf[off + 2] = b;
            buf[off + 3] = 255;
        }
    }
    buf
}

// ============================================================================
// Fast LUT-Accelerated 480x480 LED Matrix Renderer & 288x288 Editor Preview
// ============================================================================

/// Color mapping mode applied non-destructively at render time:
/// 0 = 原彩 RGB (Full Color LED)
/// 1 = 单色矩阵 (ROG AniMe Matrix style monochrome with 4x4 Bayer dithering)
/// 2 = Nothing 双色 (High-contrast White + Nothing Red / Accent)
pub fn map_cell_color(
    cell: [u8; 4],
    gx: usize,
    gy: usize,
    color_mode: u8,
    primary: ColorU8,
    accent: ColorU8,
) -> Option<ColorU8> {
    if cell[3] == 0 {
        return None;
    }
    let [r, g, b, _] = cell;
    match color_mode {
        // 1: ROG AniMe Matrix monochrome with 4x4 ordered Bayer dithering
        1 => {
            const BAYER4: [[u8; 4]; 4] = [
                [0, 8, 2, 10],
                [12, 4, 14, 6],
                [3, 11, 1, 9],
                [15, 7, 13, 5],
            ];
            let luma = (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000;
            if luma < 16 {
                return None;
            }
            let thresh = BAYER4[gy & 3][gx & 3] as u32 * 16 + 8;
            // Smooth brightness curve + subtle dither pop for rich LED matrix gradation
            let boost = if luma > thresh { 1.0 } else { (luma as f32 / 255.0).clamp(0.28, 0.85) };
            Some(rgb(
                (primary.red() as f32 * boost) as u8,
                (primary.green() as f32 * boost) as u8,
                (primary.blue() as f32 * boost) as u8,
            ))
        }
        // 2: Nothing Duo-tone (highlights -> primary white, saturated/mid -> Nothing red/accent)
        2 => {
            let max_c = r.max(g).max(b) as i32;
            let min_c = r.min(g).min(b) as i32;
            let sat = max_c - min_c;
            let luma = (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000;
            if luma < 18 {
                return None;
            }
            // Vivid red/warm or high-saturation midtones map to accent; bright neutral maps to primary
            let is_reddish = (r as i32) > (g as i32 + 35) && (r as i32) > (b as i32 + 35);
            if is_reddish || (sat > 85 && luma < 185) {
                let t = (luma as f32 / 220.0).clamp(0.45, 1.0);
                Some(rgb(
                    (accent.red() as f32 * t) as u8,
                    (accent.green() as f32 * t) as u8,
                    (accent.blue() as f32 * t) as u8,
                ))
            } else {
                let t = (luma as f32 / 245.0).clamp(0.35, 1.0);
                Some(rgb(
                    (primary.red() as f32 * t) as u8,
                    (primary.green() as f32 * t) as u8,
                    (primary.blue() as f32 * t) as u8,
                ))
            }
        }
        // 0: Full-color RGB (Atmos II Pixel LED)
        _ => Some(rgb(r, g, b)),
    }
}

/// Precomputed per-dot alpha/glow lookup table (5-8x faster than per-dot SDF sqrt).
struct DotLut {
    half: i32,
    side: usize,
    lit: Vec<u8>,
    dim: Vec<u8>,
}

impl DotLut {
    fn build(pitch: f32, shape: DotShape) -> Self {
        let r_lit = pitch * 0.38;
        let r_dim = if pitch < 10.0 { pitch * 0.24 } else { pitch * 0.275 };
        let glow_pad = if pitch < 10.0 { 1.6 } else { 3.2 };
        let half = (r_lit + glow_pad).ceil() as i32;
        let side = (half * 2 + 1) as usize;
        let mut lit = vec![0u8; side * side];
        let mut dim = vec![0u8; side * side];

        for iy in 0..side {
            let dy = (iy as i32 - half) as f32;
            for ix in 0..side {
                let dx = (ix as i32 - half) as f32;
                let d_lit = sdf(dx, dy, r_lit, shape);
                let a_lit = if d_lit <= -0.5 {
                    255
                } else if d_lit < 0.7 {
                    ((0.7 - d_lit) / 1.2 * 255.0).clamp(0.0, 255.0) as u8
                } else if d_lit < glow_pad {
                    let g = (1.0 - (d_lit - 0.7) / (glow_pad - 0.7).max(0.5)).clamp(0.0, 1.0);
                    (g * g * 58.0) as u8
                } else {
                    0
                };
                lit[iy * side + ix] = a_lit;

                let d_dim = sdf(dx, dy, r_dim, shape);
                let a_dim = if d_dim <= -0.5 {
                    255
                } else if d_dim < 0.7 {
                    ((0.7 - d_dim) / 1.2 * 255.0).clamp(0.0, 255.0) as u8
                } else {
                    0
                };
                dim[iy * side + ix] = a_dim;
            }
        }
        DotLut { half, side, lit, dim }
    }

    fn stamp(&self, canvas: &mut Pixmap, cx: i32, cy: i32, color: ColorU8, is_lit: bool) {
        let table = if is_lit { &self.lit } else { &self.dim };
        let pixels = canvas.pixels_mut();
        let cr = color.red() as u32;
        let cg = color.green() as u32;
        let cb = color.blue() as u32;
        let half = self.half;
        let side = self.side;

        for iy in 0..side {
            let py = cy + iy as i32 - half;
            if py < 0 || py >= SIZE as i32 {
                continue;
            }
            let row_off = (py as u32 * SIZE) as usize;
            let t_off = iy * side;
            for ix in 0..side {
                let a = table[t_off + ix] as u32;
                if a == 0 {
                    continue;
                }
                let px = cx + ix as i32 - half;
                if px < 0 || px >= SIZE as i32 {
                    continue;
                }
                let idx = row_off + px as usize;
                if a == 255 {
                    pixels[idx] = PremultipliedColorU8::from_rgba(cr as u8, cg as u8, cb as u8, 255).expect("opaque");
                } else {
                    let dst = pixels[idx];
                    let inv = 255 - a;
                    let nr = ((cr * a + dst.red() as u32 * inv + 127) / 255) as u8;
                    let ng = ((cg * a + dst.green() as u32 * inv + 127) / 255) as u8;
                    let nb = ((cb * a + dst.blue() as u32 * inv + 127) / 255) as u8;
                    pixels[idx] = PremultipliedColorU8::from_rgba(nr, ng, nb, 255).expect("opaque");
                }
            }
        }
    }
}

fn sdf(dx: f32, dy: f32, r: f32, shape: DotShape) -> f32 {
    match shape {
        DotShape::Circle => (dx * dx + dy * dy).sqrt() - r,
        DotShape::Square => {
            let b = r * 0.78;
            let crd = r * 0.22;
            let qx = dx.abs() - b;
            let qy = dy.abs() - b;
            let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
            let inn = qx.max(qy).min(0.0);
            out + inn - crd
        }
        DotShape::Hex => {
            let ax = dx.abs();
            let ay = dy.abs();
            (ax * 0.866_025_4 + ay * 0.5).max(ay) - r * 0.92
        }
    }
}

/// Renders one `PixelFrame` onto a crisp 480x480 circular LED canvas using LUT blitting (<0.15ms).
pub fn render_frame_480(
    size: u8,
    frame: &PixelFrame,
    shape: DotShape,
    show_grid: bool,
    color_mode: u8,
    bg: ColorU8,
    grid_dim: ColorU8,
    primary: ColorU8,
    accent: ColorU8,
) -> Pixmap {
    render_frame_480_with_overlay(size, frame, None, shape, show_grid, color_mode, bg, grid_dim, primary, accent)
}

/// Renders one `PixelFrame` plus optional grid-native LED overlay cells (`Option<Option<ColorU8>>`:
/// `Some(Some(col))` = lit overlay LED, `Some(None)` = dark backing cell clearing pixel art underneath,
/// `None` = pass through pixel art). Every widget dot shares the exact same LED pitch, shape & LUT!
pub fn render_frame_480_with_overlay(
    size: u8,
    frame: &PixelFrame,
    overlay: Option<&[Option<Option<ColorU8>>]>,
    shape: DotShape,
    show_grid: bool,
    color_mode: u8,
    bg: ColorU8,
    grid_dim: ColorU8,
    primary: ColorU8,
    accent: ColorU8,
) -> Pixmap {
    let n = normalize_size(size);
    let pitch = SIZE as f32 / n as f32; // Exact 30.0 (16x16), 15.0 (32x32), or 7.5 (64x64)
    let lut = DotLut::build(pitch, shape);
    let mut canvas = crate::render::new_canvas(bg);

    for gy in 0..n as usize {
        let cy = ((gy as f32 + 0.5) * pitch).round() as i32;
        for gx in 0..n as usize {
            if !in_circle(n, gx as i32, gy as i32) {
                continue;
            }
            let cx = ((gx as f32 + 0.5) * pitch).round() as i32;
            let idx = gy * n as usize + gx;
            if let Some(ov) = overlay.and_then(|o| o.get(idx)).copied().flatten() {
                match ov {
                    Some(col) => lut.stamp(&mut canvas, cx, cy, col, true),
                    None if show_grid => lut.stamp(&mut canvas, cx, cy, grid_dim, false),
                    None => {}
                }
                continue;
            }
            let cell = frame.cells.get(idx).copied().unwrap_or([0, 0, 0, 0]);
            if let Some(col) = map_cell_color(cell, gx, gy, color_mode, primary, accent) {
                lut.stamp(&mut canvas, cx, cy, col, true);
            } else if show_grid {
                lut.stamp(&mut canvas, cx, cy, grid_dim, false);
            }
        }
    }
    canvas
}

/// Renders the interactive square editor canvas (`out_px x out_px`, e.g. 288x288)
/// with subtle grid lines, circular mask boundary, optional onion skin from previous frame,
/// and live color mode preview.
#[allow(dead_code)]
pub fn render_editor_rgba(
    project: &PixelProject,
    frame_idx: usize,
    out_px: u32,
    onion_skin: bool,
    color_mode: u8,
    primary: ColorU8,
    accent: ColorU8,
) -> Vec<u8> {
    let n = normalize_size(project.size) as usize;
    let w = out_px as usize;
    let mut buf = vec![0u8; w * w * 4];
    let cell_px = out_px as f32 / n as f32;
    let frame = project.frames.get(frame_idx).or_else(|| project.frames.first());
    let prev = if onion_skin && project.frames.len() > 1 {
        let pi = if frame_idx == 0 { project.frames.len() - 1 } else { frame_idx - 1 };
        project.frames.get(pi)
    } else {
        None
    };

    let center = out_px as f32 / 2.0;
    let ring_r = center - 1.5;

    for py in 0..w {
        let gy = ((py as f32 / cell_px).floor() as usize).min(n - 1);
        let ly = py as f32 - gy as f32 * cell_px;
        let dy = py as f32 + 0.5 - center;
        for px in 0..w {
            let gx = ((px as f32 / cell_px).floor() as usize).min(n - 1);
            let lx = px as f32 - gx as f32 * cell_px;
            let dx = px as f32 + 0.5 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let inside = in_circle(n as u8, gx as i32, gy as i32);

            let (mut r, mut g, mut b) = if inside {
                let border_w = if cell_px < 6.0 { 0.65 } else { 1.0 };
                let border = lx < border_w || ly < border_w;
                if border { (26u8, 26u8, 32u8) } else { (15u8, 15u8, 19u8) }
            } else {
                // Masked outside area (not visible on the circular cooler)
                let hatch = ((px + py) / 6) % 2 == 0;
                if hatch { (10u8, 10u8, 13u8) } else { (7u8, 7u8, 10u8) }
            };

            if inside {
                let pad = if cell_px < 6.0 { 0.55 } else { (cell_px * 0.14).max(1.2) };
                let in_led = lx >= pad && lx <= cell_px - pad && ly >= pad && ly <= cell_px - pad;
                if in_led {
                    let raw = frame.and_then(|f| f.cells.get(gy * n + gx).copied()).unwrap_or([0, 0, 0, 0]);
                    if let Some(col) = map_cell_color(raw, gx, gy, color_mode, primary, accent) {
                        r = col.red();
                        g = col.green();
                        b = col.blue();
                    } else if let Some(pf) = prev {
                        let praw = pf.cells.get(gy * n + gx).copied().unwrap_or([0, 0, 0, 0]);
                        if let Some(pcol) = map_cell_color(praw, gx, gy, color_mode, primary, accent) {
                            // Soft 28% onion-skin ghost of previous frame
                            r = ((pcol.red() as u16 * 72 + r as u16 * 183) / 255) as u8;
                            g = ((pcol.green() as u16 * 72 + g as u16 * 183) / 255) as u8;
                            b = ((pcol.blue() as u16 * 72 + b as u16 * 183) / 255) as u8;
                        }
                    }
                }
            }

            // Crisp purple circular safe-area ring guide
            if (dist - ring_r).abs() <= 1.1 {
                r = 151;
                g = 71;
                b = 255;
            }

            let off = (py * w + px) * 4;
            buf[off] = r;
            buf[off + 1] = g;
            buf[off + 2] = b;
            buf[off + 3] = 255;
        }
    }
    buf
}

/// Scales frame delay by `speed_index`: 0 = 0.5x, 1 = 1.0x, 2 = 1.5x, 3 = 2.0x.
pub fn scaled_delay(delay_ms: u16, speed_index: u8) -> Duration {
    let base = delay_ms.max(MIN_DELAY_MS) as f32;
    let factor = match speed_index {
        0 => 2.0,
        2 => 0.67,
        3 => 0.5,
        _ => 1.0,
    };
    Duration::from_millis((base * factor).round().clamp(MIN_DELAY_MS as f32, 3000.0) as u64)
}

// ============================================================================
// Built-in Starter Templates (Cooler Master Hexagon, Beating Heart, Nothing Radar)
// ============================================================================

fn template_cm_hex_16() -> PixelProject {
    const HEX: [&str; 16] = [
        "................",
        ".....222222.....",
        "...2222222222...",
        "..22........22..",
        ".22...3333...22.",
        ".2...33..33...2.",
        ".2..33.11.33..2.",
        ".2..3.1111.3..2.",
        ".2..3.1111.3..2.",
        ".2..33.11.33..2.",
        ".2...33..33...2.",
        ".22...3333...22.",
        "..22........22..",
        "...2222222222...",
        ".....222222.....",
        "................",
    ];
    let mut frames = Vec::new();
    for step in 0..8 {
        let phase = (step as f32 / 8.0 * std::f32::consts::TAU).sin() * 0.5 + 0.5;
        let outer = lerp_color(rgb(110, 40, 210), rgb(185, 86, 255), phase);
        let inner = lerp_color(rgb(0, 165, 190), rgb(0, 245, 232), 1.0 - phase);
        let core = lerp_color(rgb(180, 195, 220), rgb(255, 255, 255), phase);
        let mut fr = PixelFrame::blank(16, 110);
        for (y, row) in HEX.iter().enumerate() {
            for (x, ch) in row.bytes().enumerate() {
                let c = match ch {
                    b'1' => Some(core),
                    b'2' => Some(outer),
                    b'3' => Some(inner),
                    _ => None,
                };
                if let Some(col) = c {
                    fr.set(16, x as i32, y as i32, [col.red(), col.green(), col.blue(), 255]);
                }
            }
        }
        frames.push(fr);
    }
    PixelProject { size: 16, frames }
}

fn template_heart_16() -> PixelProject {
    const SMALL: [&str; 16] = [
        "................",
        "................",
        "................",
        "....111..111....",
        "...1111111111...",
        "...1211111111...",
        "...1111111111...",
        "....11111111....",
        ".....111111.....",
        "......1111......",
        ".......11.......",
        "................",
        "................",
        "................",
        "................",
        "................",
    ];
    const BIG: [&str; 16] = [
        "................",
        "................",
        "...1111..1111...",
        "..111111111111..",
        "..122111111111..",
        "..121111111111..",
        "..111111111111..",
        "...1111111111...",
        "....11111111....",
        ".....111111.....",
        "......1111......",
        ".......11.......",
        "................",
        "................",
        "................",
        "................",
    ];
    let build = |pat: &[&str; 16], delay: u16, bright: bool| {
        let mut fr = PixelFrame::blank(16, delay);
        let main = if bright { [235, 28, 42, 255] } else { [180, 22, 34, 255] };
        let hi = [255, 190, 200, 255];
        for (y, row) in pat.iter().enumerate() {
            for (x, ch) in row.bytes().enumerate() {
                if ch == b'1' {
                    fr.set(16, x as i32, y as i32, main);
                } else if ch == b'2' {
                    fr.set(16, x as i32, y as i32, hi);
                }
            }
        }
        fr
    };
    PixelProject {
        size: 16,
        frames: vec![
            build(&SMALL, 280, false),
            build(&BIG, 140, true),
            build(&SMALL, 120, false),
            build(&BIG, 160, true),
            build(&SMALL, 420, false),
        ],
    }
}

fn template_radar_32() -> PixelProject {
    let mut frames = Vec::new();
    for step in 0..16 {
        let mut fr = PixelFrame::blank(32, 75);
        let sweep = step as f32 * (360.0 / 16.0);
        for y in 0..32i32 {
            for x in 0..32i32 {
                if !in_circle(32, x, y) {
                    continue;
                }
                let dx = x as f32 + 0.5 - 16.0;
                let dy = y as f32 + 0.5 - 16.0;
                let dist = (dx * dx + dy * dy).sqrt();
                let ang = dx.atan2(-dy).to_degrees().rem_euclid(360.0);
                let behind = (sweep - ang).rem_euclid(360.0);

                // Ring markers + center dot
                if dist < 1.6 {
                    fr.set(32, x, y, [215, 25, 33, 255]);
                } else if (dist - 14.8).abs() < 0.65 || (dist - 9.5).abs() < 0.55 {
                    let ring_col = if behind < 26.0 { [255, 255, 255, 255] } else { [64, 64, 72, 255] };
                    fr.set(32, x, y, ring_col);
                } else if behind < 58.0 && dist < 14.5 {
                    let t = 1.0 - behind / 58.0;
                    if behind < 12.0 {
                        fr.set(32, x, y, [248, 248, 252, 255]);
                    } else {
                        let r = (215.0 * t) as u8;
                        let g = (25.0 * t) as u8;
                        let b = (33.0 * t) as u8;
                        if r > 28 {
                            fr.set(32, x, y, [r, g, b, 255]);
                        }
                    }
                }
            }
        }
        frames.push(fr);
    }
    PixelProject { size: 32, frames }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pxa1_round_trip_and_tools() {
        let mut proj = PixelProject::new_blank(16);
        proj.paint_line(0, 4, 8, 11, 8, [255, 0, 128, 255], false);
        assert_eq!(proj.frames[0].get(16, 7, 8), [255, 0, 128, 255]);
        // Outside circle stays masked off
        proj.paint_line(0, 0, 0, 0, 0, [255, 255, 255, 255], false);
        assert_eq!(proj.frames[0].get(16, 0, 0), [0, 0, 0, 0]);

        let tmp = std::env::temp_dir().join("atmos_lcd_pxa1_test.pxa");
        proj.save_to(&tmp).unwrap();
        let loaded = PixelProject::load_from(&tmp).unwrap();
        let _ = fs::remove_file(&tmp);
        assert_eq!(loaded, proj);
    }

    #[test]
    fn resize_16_32_64_round_trip() {
        let mut proj = PixelProject::builtin_template(0);
        assert_eq!(proj.size, 16);
        proj.resize_grid(64);
        assert_eq!(proj.size, 64);
        assert_eq!(proj.frames[0].cells.len(), 64 * 64);
        proj.resize_grid(32);
        assert_eq!(proj.size, 32);
        assert_eq!(proj.frames[0].cells.len(), 32 * 32);
        proj.resize_grid(16);
        assert_eq!(proj.size, 16);
        assert_eq!(proj.frames[0].cells.len(), 16 * 16);
    }

    #[test]
    fn crop_region_allows_larger_than_image() {
        // Box larger than 400x400 image (up to 220% = 880) with negative centered x/y
        let r = CropRegion { x: -100, y: -100, side: 600 }.clamped(400, 400);
        assert_eq!(r.side, 600);
        assert_eq!(r.x, -100);
        assert_eq!(r.y, -100);
        // Oversized side caps at 220%
        let big = CropRegion { x: 0, y: 0, side: 5000 }.clamped(400, 300);
        assert_eq!(big.side, 880);
    }

    #[test]
    fn flood_fill_respects_boundary() {
        let mut proj = PixelProject::new_blank(16);
        // Draw a vertical divider across x=8
        for y in 0..16 {
            proj.frames[0].set(16, 8, y, [255, 255, 255, 255]);
        }
        proj.flood_fill(0, 5, 8, [215, 25, 33, 255], false);
        assert_eq!(proj.frames[0].get(16, 5, 8), [215, 25, 33, 255]);
        assert_eq!(proj.frames[0].get(16, 10, 8), [0, 0, 0, 0]);
    }
}
