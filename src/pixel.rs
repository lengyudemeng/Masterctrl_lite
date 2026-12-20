//! Customizable Pixel / Dot-Matrix Watchface Renderer.
//! Inspired by Cooler Master Atmos II Pixel LED cap & Nothing OS dot-matrix (Ndot) design.
//! Pure procedural anti-aliased SDF dot rendering: zero external crates, zero extra font files, <1ms/frame.

use cosmic_text::Weight;
use tiny_skia::{ColorU8, Pixmap, PremultipliedColorU8};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

use crate::config::{Config, Metric};
use crate::pixel_art::{self, PixelFrame, PixelProject};
use crate::render::{self, SIZE, TextRenderer, TextStyle, lerp_color, rgb};
use crate::stats::Sample;

const C: f32 = SIZE as f32 / 2.0;
const HOT_RED: ColorU8 = rgb(255, 42, 52);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DotShape {
    Circle,
    Square,
    Hex,
}

impl DotShape {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => DotShape::Square,
            2 => DotShape::Hex,
            _ => DotShape::Circle,
        }
    }
}

/// Exposes `(bg, grid_dim, primary, accent)` for custom pixel art rendering & editor preview.
pub fn palette_colors(index: u8) -> (ColorU8, ColorU8, ColorU8, ColorU8) {
    let p = pixel_palette(index);
    (p.bg, p.grid_dim, p.primary, p.accent)
}

/// Computes the custom background color and an adaptive unlit LED grid tint that harmonizes with it.
pub fn custom_bg_and_grid(config: &Config) -> (ColorU8, ColorU8) {
    let pal = pixel_palette(config.pixel_color_index);
    let bg = rgb(config.pixel_art_bg_r, config.pixel_art_bg_g, config.pixel_art_bg_b);
    let grid = if config.pixel_art_bg_r == 0 && config.pixel_art_bg_g == 0 && config.pixel_art_bg_b == 0 {
        pal.grid_dim
    } else {
        let luma = (bg.red() as u32 * 299 + bg.green() as u32 * 587 + bg.blue() as u32 * 114) / 1000;
        if luma < 128 {
            rgb(bg.red().saturating_add(22), bg.green().saturating_add(22), bg.blue().saturating_add(26))
        } else {
            rgb(bg.red().saturating_sub(28), bg.green().saturating_sub(28), bg.blue().saturating_sub(28))
        }
    };
    (bg, grid)
}

#[derive(Clone, Copy)]
struct PixelPalette {
    bg: ColorU8,
    grid_dim: ColorU8,
    track: ColorU8,
    primary: ColorU8,
    secondary: ColorU8,
    accent: ColorU8,
    accent2: ColorU8,
}

fn pixel_palette(index: u8) -> PixelPalette {
    match index {
        // 1: 酷冷幻紫 (Cooler Master Purple + Neon Cyan)
        1 => PixelPalette {
            bg: rgb(3, 3, 6),
            grid_dim: rgb(22, 18, 30),
            track: rgb(52, 44, 68),
            primary: rgb(248, 248, 255),
            secondary: rgb(166, 160, 194),
            accent: rgb(158, 71, 255),
            accent2: rgb(0, 239, 228),
        },
        // 2: 矩阵霓虹绿 (Matrix / Retro Green LED)
        2 => PixelPalette {
            bg: rgb(2, 5, 3),
            grid_dim: rgb(12, 26, 15),
            track: rgb(26, 56, 32),
            primary: rgb(96, 255, 128),
            secondary: rgb(42, 172, 78),
            accent: rgb(186, 255, 64),
            accent2: rgb(0, 235, 156),
        },
        // 3: 复古琥珀 (Amber Dot-Matrix / Nixie Transit)
        3 => PixelPalette {
            bg: rgb(6, 4, 1),
            grid_dim: rgb(26, 18, 9),
            track: rgb(62, 42, 18),
            primary: rgb(255, 188, 42),
            secondary: rgb(186, 124, 28),
            accent: rgb(255, 86, 24),
            accent2: rgb(255, 224, 118),
        },
        // 4: 冰川青蓝 (Glacier Cyan / Electric Blue)
        4 => PixelPalette {
            bg: rgb(2, 5, 10),
            grid_dim: rgb(14, 24, 36),
            track: rgb(32, 52, 76),
            primary: rgb(236, 250, 255),
            secondary: rgb(124, 178, 214),
            accent: rgb(0, 239, 228),
            accent2: rgb(48, 156, 255),
        },
        // 5: 极简纯白 (Monochrome High-Contrast White)
        5 => PixelPalette {
            bg: rgb(0, 0, 0),
            grid_dim: rgb(20, 20, 22),
            track: rgb(56, 56, 62),
            primary: rgb(255, 255, 255),
            secondary: rgb(150, 150, 160),
            accent: rgb(224, 224, 234),
            accent2: rgb(172, 172, 184),
        },
        // 0: Nothing 红白 (Signature Nothing OS: Pure OLED Black + White Ndot + Nothing Red #D71921)
        _ => PixelPalette {
            bg: rgb(0, 0, 0),
            grid_dim: rgb(19, 19, 23),
            track: rgb(48, 48, 56),
            primary: rgb(246, 246, 250),
            secondary: rgb(148, 148, 158),
            accent: rgb(215, 25, 33),
            accent2: rgb(255, 72, 78),
        },
    }
}

struct MetricInfo {
    short_label: &'static str,
    value_ascii: String,
    fraction: f32,
    hot: bool,
}

fn read_pixel_metric(metric: Metric, s: &Sample, config: &Config) -> MetricInfo {
    match metric {
        Metric::CpuTemp => {
            let hot = s.cpu_temp.is_some_and(|t| t >= config.warn_temp as u32);
            let value_ascii = s.cpu_temp.map_or_else(|| "--°C".into(), |t| format!("{t}°C"));
            let fraction = s.cpu_temp.map_or(0.0, |t| (t as f32 / 100.0).clamp(0.0, 1.0));
            MetricInfo { short_label: "CPU", value_ascii, fraction, hot }
        }
        Metric::CpuLoad => MetricInfo {
            short_label: "CPU",
            value_ascii: format!("{:.0}%", s.cpu_load.clamp(0.0, 100.0)),
            fraction: (s.cpu_load / 100.0).clamp(0.0, 1.0),
            hot: false,
        },
        Metric::GpuTemp => {
            let hot = s.gpu_temp.is_some_and(|t| t >= config.warn_temp as u32);
            let value_ascii = s.gpu_temp.map_or_else(|| "--°C".into(), |t| format!("{t}°C"));
            let fraction = s.gpu_temp.map_or(0.0, |t| (t as f32 / 100.0).clamp(0.0, 1.0));
            MetricInfo { short_label: "GPU", value_ascii, fraction, hot }
        }
        Metric::GpuLoad => MetricInfo {
            short_label: "GPU",
            value_ascii: s.gpu_load.map_or_else(|| "--%".into(), |l| format!("{l}%")),
            fraction: s.gpu_load.map_or(0.0, |l| (l as f32 / 100.0).clamp(0.0, 1.0)),
            hot: false,
        },
        Metric::MemLoad => MetricInfo {
            short_label: "MEM",
            value_ascii: format!("{}%", s.mem_load.min(100)),
            fraction: (s.mem_load as f32 / 100.0).clamp(0.0, 1.0),
            hot: false,
        },
    }
}

fn read_metric_tag(metric: Metric) -> &'static str {
    match metric {
        Metric::CpuTemp => "CPU TMP",
        Metric::CpuLoad => "CPU USE",
        Metric::GpuTemp => "GPU TMP",
        Metric::GpuLoad => "GPU USE",
        Metric::MemLoad => "MEM USE",
    }
}

fn pick_third_metric(m1: Metric, m2: Metric) -> Metric {
    const ORDER: [Metric; 5] = [Metric::MemLoad, Metric::GpuTemp, Metric::CpuLoad, Metric::GpuLoad, Metric::CpuTemp];
    ORDER.into_iter().find(|&m| m != m1 && m != m2).unwrap_or(Metric::MemLoad)
}

/// Main entry point for the customizable Pixel / Dot-Matrix watchface.
pub fn draw(text: &mut TextRenderer, s: &Sample, config: &Config) -> Pixmap {
    let pal = pixel_palette(config.pixel_color_index);
    let shape = DotShape::from_u8(config.pixel_dot_shape);
    let now = local_time();

    match config.pixel_style {
        1 => style_dual_dot(text, s, config, pal, shape, &now),
        2 => style_atmos_pixel(text, s, config, pal, shape, &now),
        3 => style_geek_matrix(text, s, config, pal, shape, &now),
        4 => {
            let proj = PixelProject::load_or_default();
            let frame = proj.frames.first().cloned().unwrap_or_else(|| PixelFrame::blank(proj.size, 120));
            draw_custom_frame(s, config, proj.size, &frame)
        }
        _ => style_nothing_clock(text, s, config, pal, shape, &now),
    }
}

/// Renders one custom pixel-art frame with LUT dot acceleration, custom background color,
/// and grid-native CPU / GPU / Clock dot-matrix modules sharing the exact LED cell scale.
pub fn draw_custom_frame(s: &Sample, config: &Config, size: u8, frame: &PixelFrame) -> Pixmap {
    draw_custom_frame_with_guides(s, config, size, frame, None, None)
}

/// Same as `draw_custom_frame`, with optional preview-only magnetic snap alignment guide lines.
pub fn draw_custom_frame_with_guides(
    s: &Sample,
    config: &Config,
    size: u8,
    frame: &PixelFrame,
    guide_x: Option<i16>,
    guide_y: Option<i16>,
) -> Pixmap {
    let pal = pixel_palette(config.pixel_color_index);
    let shape = DotShape::from_u8(config.pixel_dot_shape);
    let (bg, grid_dim) = custom_bg_and_grid(config);
    let n = pixel_art::normalize_size(size);
    let pitch = SIZE as f32 / n as f32;

    let has_overlay = config.pixel_art_show_cpu || config.pixel_art_show_gpu || config.pixel_art_hud != 0;
    let overlay_buf = if has_overlay {
        let mut ov: Vec<Option<Option<ColorU8>>> = vec![None; n as usize * n as usize];

        if config.pixel_art_hud == 1 {
            let now = local_time();
            let time_str = format!("{:02}:{:02}", now.wHour, now.wMinute);
            stamp_grid_clock(&mut ov, n, &time_str, pal.primary, pal.accent);
        }

        if config.pixel_art_show_cpu {
            let metric = if config.pixel_art_cpu_mode == 1 { Metric::CpuLoad } else { Metric::CpuTemp };
            let info = read_pixel_metric(metric, s, config);
            let gx = (config.pixel_art_cpu_x as f32 / pitch).round() as i32;
            let gy = (config.pixel_art_cpu_y as f32 / pitch).round() as i32;
            stamp_grid_widget(
                &mut ov,
                n,
                gx,
                gy,
                config.pixel_art_widget_scale,
                info.short_label,
                &info.value_ascii,
                if info.hot { HOT_RED } else { pal.accent2 },
                if info.hot { HOT_RED } else { pal.primary },
            );
        }

        if config.pixel_art_show_gpu {
            let metric = if config.pixel_art_gpu_mode == 1 { Metric::GpuLoad } else { Metric::GpuTemp };
            let info = read_pixel_metric(metric, s, config);
            let gx = (config.pixel_art_gpu_x as f32 / pitch).round() as i32;
            let gy = (config.pixel_art_gpu_y as f32 / pitch).round() as i32;
            stamp_grid_widget(
                &mut ov,
                n,
                gx,
                gy,
                config.pixel_art_widget_scale,
                info.short_label,
                &info.value_ascii,
                if info.hot { HOT_RED } else { pal.accent },
                if info.hot { HOT_RED } else { pal.primary },
            );
        }

        Some(ov)
    } else {
        None
    };

    let mut canvas = pixel_art::render_frame_480_with_overlay(
        n,
        frame,
        overlay_buf.as_deref(),
        shape,
        config.pixel_show_grid,
        config.pixel_art_color_mode,
        bg,
        grid_dim,
        pal.primary,
        pal.accent,
    );

    // Preview-only magnetic snap guide lines (never drawn on physical cooler stream)
    if let Some(gx) = guide_x {
        draw_snap_line(&mut canvas, gx as i32, true);
    }
    if let Some(gy) = guide_y {
        draw_snap_line(&mut canvas, gy as i32, false);
    }

    canvas
}

fn draw_snap_line(canvas: &mut Pixmap, pos: i32, vertical: bool) {
    let pixels = canvas.pixels_mut();
    for k in 12..(SIZE as i32 - 12) {
        if (k / 6) % 2 != 0 {
            continue;
        }
        let (x, y) = if vertical { (pos, k) } else { (k, pos) };
        if x < 0 || y < 0 || x >= SIZE as i32 || y >= SIZE as i32 {
            continue;
        }
        let dx = x as f32 - C;
        let dy = y as f32 - C;
        if dx * dx + dy * dy > 228.0 * 228.0 {
            continue;
        }
        let idx = (y as u32 * SIZE + x as u32) as usize;
        let dst = pixels[idx];
        // Blend glowing cyan (#00EFE4) at 75% alpha
        let nr = ((0u32 * 190 + dst.red() as u32 * 65) / 255) as u8;
        let ng = ((239u32 * 190 + dst.green() as u32 * 65) / 255) as u8;
        let nb = ((228u32 * 190 + dst.blue() as u32 * 65) / 255) as u8;
        pixels[idx] = PremultipliedColorU8::from_rgba(nr, ng, nb, 255).expect("opaque");
    }
}

fn ov_set(ov: &mut [Option<Option<ColorU8>>], n: u8, x: i32, y: i32, val: Option<ColorU8>) {
    let ni = n as i32;
    if x >= 0 && y >= 0 && x < ni && y < ni && pixel_art::in_circle(n, x, y) {
        ov[(y * ni + x) as usize] = Some(val);
    }
}

fn measure_3x5_cols(text: &str) -> i32 {
    let mut cols = 0i32;
    for (i, ch) in text.chars().enumerate() {
        let (w, _) = glyph_3x5(ch);
        if i > 0 {
            cols += 1;
        }
        cols += w as i32;
    }
    cols
}

fn ov_stamp_3x5(ov: &mut [Option<Option<ColorU8>>], n: u8, text: &str, x0: i32, y0: i32, col: ColorU8) {
    let mut x = x0;
    for ch in text.chars() {
        let (w, rows) = glyph_3x5(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for cx_i in 0..w as usize {
                let mask = 1u8 << (w as usize - 1 - cx_i);
                if bits & mask != 0 {
                    ov_set(ov, n, x + cx_i as i32, y0 + ry as i32, Some(col));
                }
            }
        }
        x += w as i32 + 1;
    }
}

fn ov_stamp_5x7(ov: &mut [Option<Option<ColorU8>>], n: u8, text: &str, x0: i32, y0: i32, scale: i32, col: ColorU8) {
    let mut x = x0;
    for ch in text.chars() {
        let (w, rows) = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for cx_i in 0..w as usize {
                let mask = 1u8 << (w as usize - 1 - cx_i);
                if bits & mask != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            ov_set(ov, n, x + cx_i as i32 * scale + sx, y0 + ry as i32 * scale + sy, Some(col));
                        }
                    }
                }
            }
        }
        x += (w as i32 + 1) * scale;
    }
}

fn stamp_grid_clock(ov: &mut [Option<Option<ColorU8>>], n: u8, time: &str, primary: ColorU8, accent: ColorU8) {
    match n {
        16 => {
            // Compact 16x16: HH:MM with 0-gap colon fits inside 15 cells
            let chars: Vec<char> = time.chars().collect();
            let y0 = 10;
            let mut x = 1;
            for ch in chars {
                let (w, rows) = glyph_3x5(ch);
                let c = if ch == ':' { accent } else { primary };
                for (ry, &bits) in rows.iter().enumerate() {
                    for cx_i in 0..w as usize {
                        if bits & (1u8 << (w as usize - 1 - cx_i)) != 0 {
                            ov_set(ov, n, x + cx_i as i32, y0 + ry as i32, Some(c));
                        }
                    }
                }
                x += w as i32 + if ch == ':' { 0 } else { 1 };
            }
        }
        32 => {
            let cols = measure_3x5_cols(time);
            let x0 = (32 - cols) / 2;
            let y0 = 24;
            ov_stamp_3x5(ov, n, time, x0, y0, primary);
        }
        _ => {
            let cols = measure_5x7_cols(time) as i32;
            let x0 = (64 - cols) / 2;
            let y0 = 51;
            ov_stamp_5x7(ov, n, time, x0, y0, 1, primary);
        }
    }
}

/// Stamps a CPU or GPU telemetry block directly onto the N×N LED matrix at exact grid scale (transparent background).
/// `scale`: 0 = 小, 1 = 中, 2 = 大.
fn stamp_grid_widget(
    ov: &mut [Option<Option<ColorU8>>],
    n: u8,
    cx: i32,
    cy: i32,
    scale: u8,
    tag: &str,
    value: &str,
    tag_col: ColorU8,
    val_col: ColorU8,
) {
    let short_val = value.strip_suffix('C').unwrap_or(value);
    let prefix = &tag[..1.min(tag.len())]; // "C" or "G"

    match (n, scale) {
        // --- 16x16 grid (pitch = 30px) ---
        (16, 0) => {
            let vc = measure_3x5_cols(short_val);
            let total_w = vc + 2;
            let x0 = (cx - total_w / 2).clamp(1, 16 - total_w - 1);
            let y0 = (cy - 2).clamp(1, 16 - 6);
            ov_set(ov, n, x0, y0 + 1, Some(tag_col));
            ov_set(ov, n, x0, y0 + 2, Some(tag_col));
            ov_set(ov, n, x0, y0 + 3, Some(tag_col));
            ov_stamp_3x5(ov, n, short_val, x0 + 2, y0, val_col);
        }
        (16, 1) => {
            let pc = measure_3x5_cols(prefix);
            let vc = measure_3x5_cols(short_val);
            let total_w = pc + 1 + vc;
            let x0 = (cx - total_w / 2).clamp(0, (16 - total_w).max(0));
            let y0 = (cy - 2).clamp(1, 16 - 6);
            ov_stamp_3x5(ov, n, prefix, x0, y0, tag_col);
            ov_stamp_3x5(ov, n, short_val, x0 + pc + 1, y0, val_col);
        }
        (16, _) => {
            let vc = measure_5x7_cols(short_val) as i32;
            let x0 = (cx - vc / 2).clamp(0, (16 - vc).max(0));
            let y0 = (cy - 3).clamp(1, 16 - 8);
            ov_stamp_5x7(ov, n, short_val, x0, y0, 1, val_col);
            for dx in 0..3 {
                ov_set(ov, n, cx - 1 + dx, y0 + 8, Some(tag_col));
            }
        }

        // --- 32x32 grid (pitch = 15px) ---
        (32, 0) => {
            let pc = measure_3x5_cols(prefix);
            let vc = measure_3x5_cols(value);
            let total_w = pc + 2 + vc;
            let x0 = (cx - total_w / 2).clamp(2, (32 - total_w - 2).max(2));
            let y0 = (cy - 2).clamp(2, 32 - 7);
            ov_stamp_3x5(ov, n, prefix, x0, y0, tag_col);
            ov_stamp_3x5(ov, n, value, x0 + pc + 2, y0, val_col);
        }
        (32, 1) => {
            let tc = measure_3x5_cols(tag);
            let vc = measure_3x5_cols(short_val);
            let total_w = tc + 2 + vc;
            let x0 = (cx - total_w / 2).clamp(2, (32 - total_w - 2).max(2));
            let y0 = (cy - 2).clamp(2, 32 - 7);
            ov_stamp_3x5(ov, n, tag, x0, y0, tag_col);
            ov_stamp_3x5(ov, n, short_val, x0 + tc + 2, y0, val_col);
        }
        (32, _) => {
            let tc = measure_3x5_cols(tag);
            let vc = measure_5x7_cols(value) as i32;
            let total_w = tc.max(vc);
            let total_h = 5 + 1 + 7;
            let x0 = (cx - total_w / 2).clamp(2, (32 - total_w - 2).max(2));
            let y0 = (cy - total_h / 2).clamp(2, 32 - total_h - 2);
            ov_stamp_3x5(ov, n, tag, x0 + (total_w - tc) / 2, y0, tag_col);
            ov_stamp_5x7(ov, n, value, x0 + (total_w - vc) / 2, y0 + 6, 1, val_col);
        }

        // --- 64x64 grid (pitch = 7.5px) ---
        (_, 0) => {
            let tc = measure_3x5_cols(tag);
            let vc = measure_3x5_cols(value);
            let total_w = tc + 2 + vc;
            let x0 = (cx - total_w / 2).clamp(4, (64 - total_w - 4).max(4));
            let y0 = (cy - 2).clamp(4, 64 - 9);
            ov_stamp_3x5(ov, n, tag, x0, y0, tag_col);
            ov_stamp_3x5(ov, n, value, x0 + tc + 2, y0, val_col);
        }
        (_, 1) => {
            let tc = measure_5x7_cols(tag) as i32;
            let vc = measure_5x7_cols(value) as i32;
            let total_w = tc + 3 + vc;
            let x0 = (cx - total_w / 2).clamp(4, (64 - total_w - 4).max(4));
            let y0 = (cy - 3).clamp(4, 64 - 11);
            ov_stamp_5x7(ov, n, tag, x0, y0, 1, tag_col);
            ov_stamp_5x7(ov, n, value, x0 + tc + 3, y0, 1, val_col);
        }
        (_, _) => {
            let tc = measure_5x7_cols(tag) as i32;
            let vc = measure_5x7_cols(value) as i32 * 2;
            let total_w = tc.max(vc);
            let total_h = 7 + 2 + 14;
            let x0 = (cx - total_w / 2).clamp(4, (64 - total_w - 4).max(4));
            let y0 = (cy - total_h / 2).clamp(4, 64 - total_h - 4);
            ov_stamp_5x7(ov, n, tag, x0 + (total_w - tc) / 2, y0, 1, tag_col);
            ov_stamp_5x7(ov, n, value, x0 + (total_w - vc) / 2, y0 + 9, 2, val_col);
        }
    }
}

/// Style 0: Nothing 时钟 — 60-dot polar seconds ring + Ndot hero clock + dual dot widgets.
fn style_nothing_clock(
    text: &mut TextRenderer,
    s: &Sample,
    config: &Config,
    pal: PixelPalette,
    shape: DotShape,
    now: &SYSTEMTIME,
) -> Pixmap {
    let mut canvas = render::new_canvas(pal.bg);
    if config.pixel_show_grid {
        draw_matrix_substrate(&mut canvas, 12.0, 200.0, 2.2, shape, pal.grid_dim);
    }

    // Outer 60-dot Nothing OS seconds ring
    let sec = now.wSecond as usize % 60;
    for i in 0..60 {
        let ang = (i as f32 * 6.0).to_radians();
        let x = C + 219.0 * ang.sin();
        let y = C - 219.0 * ang.cos();
        let is_cardinal = i % 15 == 0;
        let is_five = i % 5 == 0;
        if i == sec {
            draw_dot(&mut canvas, x, y, 5.2, shape, pal.accent, true);
        } else if i < sec {
            let r = if is_cardinal { 4.1 } else if is_five { 3.5 } else { 2.8 };
            let col = if is_cardinal { pal.primary } else { pal.secondary };
            draw_dot(&mut canvas, x, y, r, shape, col, false);
        } else {
            let r = if is_cardinal { 3.6 } else if is_five { 3.0 } else { 2.3 };
            let col = if is_cardinal { lerp_color(pal.track, pal.secondary, 0.45) } else { pal.track };
            draw_dot(&mut canvas, x, y, r, shape, col, false);
        }
    }

    // Top zone: icon or custom text + pixel date
    let has_icon = config.pixel_icon < 4;
    if !config.custom_text.is_empty() {
        draw_custom_banner(text, &mut canvas, &config.custom_text, C, 92.0, 5.0, shape, pal.accent2);
    } else if has_icon {
        draw_pixel_icon(&mut canvas, config.pixel_icon, C, 84.0, 4.4, shape, pal);
        let date = format_date_ascii(now);
        draw_dot_text_5x7(&mut canvas, &date, C, 126.0, 4.4, shape, pal.secondary, false);
    } else {
        let date = format_date_ascii(now);
        draw_dot_text_5x7(&mut canvas, &date, C, 108.0, 5.2, shape, pal.secondary, false);
    }

    // Center Hero: Big Nothing Ndot Clock HH:MM (pitch=11.2 -> ~280px wide, ~78px tall)
    let hh = format!("{:02}", now.wHour);
    let mm = format!("{:02}", now.wMinute);
    let pitch = 11.2;
    let colon_col = if now.wSecond % 2 == 0 {
        pal.accent
    } else {
        lerp_color(pal.accent, pal.bg, 0.58)
    };
    draw_dot_clock_5x7(&mut canvas, &hh, &mm, C, 202.0, pitch, shape, pal.primary, colon_col);

    // Dotted horizontal divider with Nothing red center dot
    draw_dot_divider(&mut canvas, C, 266.0, 27, 9.5, shape, pal.track, pal.accent);

    // Bottom Dual Nothing Widgets (Slot 1 left, Slot 2 right)
    let m1 = Metric::from_u8(config.slot1_metric);
    let m2 = Metric::from_u8(config.slot2_metric);
    let r1 = read_pixel_metric(m1, s, config);
    let r2 = read_pixel_metric(m2, s, config);

    draw_nothing_mini_widget(&mut canvas, 152.0, 326.0, &r1, shape, pal);
    draw_nothing_mini_widget(&mut canvas, 328.0, 326.0, &r2, shape, pal);

    // Vertical dotted separator between the two widgets
    for k in 0..7 {
        draw_dot(&mut canvas, C, 290.0 + k as f32 * 11.0, 2.0, shape, pal.track, false);
    }

    // Bottom subtle status dots (MEM % or 3rd metric)
    let m3 = pick_third_metric(m1, m2);
    let r3 = read_pixel_metric(m3, s, config);
    let foot = format!("{} {}", r3.short_label, r3.value_ascii);
    draw_dot_text_5x7(&mut canvas, &foot, C, 404.0, 4.0, shape, pal.secondary, false);

    canvas
}

fn draw_nothing_mini_widget(canvas: &mut Pixmap, cx: f32, cy: f32, info: &MetricInfo, shape: DotShape, pal: PixelPalette) {
    let val_col = if info.hot { HOT_RED } else { pal.primary };
    let lbl_col = if info.hot { HOT_RED } else { pal.accent };
    draw_dot_text_5x7(canvas, info.short_label, cx, cy - 30.0, 3.8, shape, lbl_col, false);
    draw_dot_text_5x7(canvas, &info.value_ascii, cx, cy + 6.0, 5.4, shape, val_col, true);
    draw_dot_bar(canvas, cx, cy + 36.0, 10, 9.0, 2.6, info.fraction, shape, if info.hot { HOT_RED } else { pal.accent }, pal.track);
}

/// Style 1: 双数点阵 — Dual semicircular dot-matrix gauges + strictly symmetric upper/lower values.
fn style_dual_dot(
    text: &mut TextRenderer,
    s: &Sample,
    config: &Config,
    pal: PixelPalette,
    shape: DotShape,
    now: &SYSTEMTIME,
) -> Pixmap {
    let mut canvas = render::new_canvas(pal.bg);
    if config.pixel_show_grid {
        draw_matrix_substrate(&mut canvas, 12.0, 192.0, 2.2, shape, pal.grid_dim);
    }

    let m1 = Metric::from_u8(config.slot1_metric);
    let m2 = Metric::from_u8(config.slot2_metric);
    let r1 = read_pixel_metric(m1, s, config);
    let r2 = read_pixel_metric(m2, s, config);

    // Outer dual semicircular dot arcs (24 dots per side, bottom -> top)
    let count = 24usize;
    let lit1 = ((r1.fraction * count as f32).round() as usize).clamp(1, count);
    let lit2 = ((r2.fraction * count as f32).round() as usize).clamp(1, count);
    for i in 0..count {
        let t = i as f32 / (count - 1) as f32;
        // Left semicircle: 192° -> 348° (clockwise bottom to top)
        let ang_l = (192.0 + t * 156.0).to_radians();
        let xl = C + 216.0 * ang_l.sin();
        let yl = C - 216.0 * ang_l.cos();
        let active_l = i < lit1 && r1.fraction > 0.005;
        let col_l = if active_l {
            if r1.hot { HOT_RED } else { lerp_color(pal.accent2, pal.accent, t) }
        } else {
            pal.track
        };
        draw_dot(&mut canvas, xl, yl, if active_l { 4.4 } else { 3.1 }, shape, col_l, active_l);

        // Right semicircle: 168° -> 12° (counter-clockwise bottom to top)
        let ang_r = (168.0 - t * 156.0).to_radians();
        let xr = C + 216.0 * ang_r.sin();
        let yr = C - 216.0 * ang_r.cos();
        let active_r = i < lit2 && r2.fraction > 0.005;
        let col_r = if active_r {
            if r2.hot { HOT_RED } else { lerp_color(pal.accent, pal.primary, t * 0.55) }
        } else {
            pal.track
        };
        draw_dot(&mut canvas, xr, yr, if active_r { 4.4 } else { 3.1 }, shape, col_r, active_r);
    }

    // Top clock or custom text
    if !config.custom_text.is_empty() {
        draw_custom_banner(text, &mut canvas, &config.custom_text, C, 78.0, 4.4, shape, pal.secondary);
    } else {
        let time = format!("{:02}:{:02}", now.wHour, now.wMinute);
        draw_dot_text_5x7(&mut canvas, &time, C, 78.0, 4.6, shape, pal.secondary, false);
    }

    // Upper slot (identical font pitch & sizing as lower slot)
    let c1 = if r1.hot { HOT_RED } else { pal.accent2 };
    draw_dot_text_5x7(&mut canvas, read_metric_tag(m1), C, 122.0, 4.0, shape, c1, false);
    draw_dot_text_5x7(&mut canvas, &r1.value_ascii, C, 174.0, 9.0, shape, if r1.hot { HOT_RED } else { pal.primary }, true);

    // Center dotted divider
    draw_dot_divider(&mut canvas, C, C, 25, 9.5, shape, pal.track, pal.accent);

    // Lower slot (identical font pitch & sizing as upper slot)
    let c2 = if r2.hot { HOT_RED } else { pal.accent };
    draw_dot_text_5x7(&mut canvas, read_metric_tag(m2), C, 274.0, 4.0, shape, c2, false);
    draw_dot_text_5x7(&mut canvas, &r2.value_ascii, C, 326.0, 9.0, shape, if r2.hot { HOT_RED } else { pal.primary }, true);

    // Bottom subtle third metric or pixel icon
    if config.pixel_icon < 4 {
        draw_pixel_icon(&mut canvas, config.pixel_icon, C, 398.0, 3.6, shape, pal);
    } else {
        let m3 = pick_third_metric(m1, m2);
        let r3 = read_pixel_metric(m3, s, config);
        let foot = format!("{} {}", r3.short_label, r3.value_ascii);
        draw_dot_text_5x7(&mut canvas, &foot, C, 398.0, 4.2, shape, pal.secondary, false);
    }

    canvas
}

/// Style 2: 龙影像素 — Pure unified 40×40 (pitch=12px) hardware LED matrix tribute to Atmos II Pixel LED cap!
fn style_atmos_pixel(
    text: &mut TextRenderer,
    s: &Sample,
    config: &Config,
    pal: PixelPalette,
    shape: DotShape,
    now: &SYSTEMTIME,
) -> Pixmap {
    const N: usize = 40;
    const PITCH: f32 = SIZE as f32 / N as f32; // 12.0 px exact
    let mut grid: [[Option<(ColorU8, bool)>; N]; N] = [[None; N]; N];

    let in_circle = |gx: i32, gy: i32| -> bool {
        let dx = gx as f32 + 0.5 - (N as f32 / 2.0);
        let dy = gy as f32 + 0.5 - (N as f32 / 2.0);
        dx * dx + dy * dy <= 19.35 * 19.35
    };
    let mut set_cell = |gx: i32, gy: i32, col: ColorU8, glow: bool| {
        if gx >= 0 && gy >= 0 && gx < N as i32 && gy < N as i32 && in_circle(gx, gy) {
            grid[gy as usize][gx as usize] = Some((col, glow));
        }
    };

    // Stepped LED matrix circular bezel (authentic Atmos II Pixel LED look!)
    let m1 = Metric::from_u8(config.slot1_metric);
    let m2 = Metric::from_u8(config.slot2_metric);
    let r1 = read_pixel_metric(m1, s, config);
    let r2 = read_pixel_metric(m2, s, config);
    let hero_col = if r1.hot { HOT_RED } else { pal.primary };
    let accent_col = if r1.hot { HOT_RED } else { pal.accent };

    for gy in 0..N as i32 {
        for gx in 0..N as i32 {
            let dx = gx as f32 + 0.5 - (N as f32 / 2.0);
            let dy = gy as f32 + 0.5 - (N as f32 / 2.0);
            let d = (dx * dx + dy * dy).sqrt();
            if (18.2..=19.35).contains(&d) {
                // Sweep border according to Slot 1 fraction clockwise from 12 o'clock
                let ang = dx.atan2(-dy).to_degrees().rem_euclid(360.0) / 360.0;
                if ang <= r1.fraction.max(0.04) {
                    let c = if r1.hot { HOT_RED } else { lerp_color(pal.accent, pal.accent2, ang) };
                    set_cell(gx, gy, c, true);
                } else {
                    set_cell(gx, gy, pal.track, false);
                }
            }
        }
    }

    let has_icon = config.pixel_icon < 4;
    if has_icon {
        // 11×11 Pixel Mascot centered at top (rows 3..13)
        stamp_icon_on_grid(config.pixel_icon, 14, 3, pal, &mut set_cell);
    } else {
        // Compact 3×5 clock at top when no icon selected
        let time = format!("{:02}:{:02}", now.wHour, now.wMinute);
        stamp_text_3x5_centered(&time, 20, 6, pal.secondary, false, &mut set_cell);
    }

    // Giant 5×7 Hero Metric directly on the 40×40 hardware LED matrix!
    let val_y = if has_icon { 16 } else { 14 };
    stamp_text_5x7_centered(&r1.value_ascii, 20, val_y, hero_col, true, &mut set_cell);

    // Chunky 2-row LED VU progress bar (20 cells wide, safely inside circle)
    let bar_y = if has_icon { 25 } else { 23 };
    let bar_w = 20i32;
    let bar_x0 = (N as i32 - bar_w) / 2;
    let filled = ((r1.fraction * bar_w as f32).round() as i32).clamp(1, bar_w);
    for i in 0..bar_w {
        let active = i < filled && r1.fraction > 0.005;
        let t = i as f32 / (bar_w - 1) as f32;
        let col = if active {
            if r1.hot { HOT_RED } else { lerp_color(pal.accent2, accent_col, t) }
        } else {
            pal.track
        };
        set_cell(bar_x0 + i, bar_y, col, active);
        set_cell(bar_x0 + i, bar_y + 1, col, active);
    }

    // Bottom 3×5 Slot 2 readout or ASCII custom text (rows 29..33 — safely inside circular border)
    let bot_y = if has_icon { 29 } else { 28 };
    let use_cjk_overlay = !config.custom_text.is_empty() && !is_dot_ascii(&config.custom_text);
    if !config.custom_text.is_empty() && !use_cjk_overlay {
        let up = config.custom_text.to_ascii_uppercase();
        let trimmed: String = up.chars().take(8).collect();
        stamp_text_3x5_centered(&trimmed, 20, bot_y, pal.accent2, false, &mut set_cell);
    } else if !use_cjk_overlay {
        let sub = format!("{} {}", r2.short_label, r2.value_ascii);
        stamp_text_3x5_centered(&sub, 20, bot_y, if r2.hot { HOT_RED } else { pal.secondary }, false, &mut set_cell);
    }

    // Rasterize the entire unified 40×40 LED matrix in one coherent pass
    let mut canvas = render::new_canvas(pal.bg);
    for gy in 0..N {
        for gx in 0..N {
            if !in_circle(gx as i32, gy as i32) {
                continue;
            }
            let cx = (gx as f32 + 0.5) * PITCH;
            let cy = (gy as f32 + 0.5) * PITCH;
            match grid[gy][gx] {
                Some((col, glow)) => draw_dot(&mut canvas, cx, cy, 4.35, shape, col, glow),
                None if config.pixel_show_grid => draw_dot(&mut canvas, cx, cy, 3.2, shape, pal.grid_dim, false),
                None => {}
            }
        }
    }

    if use_cjk_overlay {
        text.draw_centered(
            &mut canvas,
            &config.custom_text,
            C,
            (bot_y as f32 + 2.5) * PITCH,
            &TextStyle { size: 22.0, weight: Weight::BOLD, color: pal.accent2, ..TextStyle::default() },
        );
    }

    canvas
}

/// Style 3: 极客矩阵 — Nothing OS multi-row dot-matrix telemetry dashboard (Clock + 3 LED bar meters).
fn style_geek_matrix(
    text: &mut TextRenderer,
    s: &Sample,
    config: &Config,
    pal: PixelPalette,
    shape: DotShape,
    now: &SYSTEMTIME,
) -> Pixmap {
    let mut canvas = render::new_canvas(pal.bg);
    if config.pixel_show_grid {
        draw_matrix_substrate(&mut canvas, 12.0, 200.0, 2.1, shape, pal.grid_dim);
    }

    // Minimalist 36-dot perimeter bezel with subtle moving heartbeat dot
    let beat = (now.wSecond as usize * 36 / 60) % 36;
    for i in 0..36 {
        let ang = (i as f32 * 10.0).to_radians();
        let x = C + 220.0 * ang.sin();
        let y = C - 220.0 * ang.cos();
        if i == beat {
            draw_dot(&mut canvas, x, y, 4.6, shape, pal.accent, true);
        } else if i % 9 == 0 {
            draw_dot(&mut canvas, x, y, 3.2, shape, pal.secondary, false);
        } else {
            draw_dot(&mut canvas, x, y, 2.1, shape, pal.track, false);
        }
    }

    // Top compact dot-matrix clock + optional icon
    let time = format!("{:02}:{:02}", now.wHour, now.wMinute);
    if config.pixel_icon < 4 {
        draw_pixel_icon(&mut canvas, config.pixel_icon, 166.0, 96.0, 3.4, shape, pal);
        draw_dot_text_5x7(&mut canvas, &time, 270.0, 96.0, 6.2, shape, pal.primary, true);
    } else {
        draw_dot_text_5x7(&mut canvas, &time, C, 96.0, 6.8, shape, pal.primary, true);
    }

    draw_dot_divider(&mut canvas, C, 140.0, 25, 9.5, shape, pal.track, pal.accent);

    // 3 Telemetry Rows (Slot 1, Slot 2, 3rd distinct metric)
    let m1 = Metric::from_u8(config.slot1_metric);
    let m2 = Metric::from_u8(config.slot2_metric);
    let m3 = pick_third_metric(m1, m2);
    let rows = [
        (read_pixel_metric(m1, s, config), pal.accent2),
        (read_pixel_metric(m2, s, config), pal.accent),
        (read_pixel_metric(m3, s, config), pal.primary),
    ];

    let row_ys = [180.0, 248.0, 316.0];
    for ((info, bar_col), y) in rows.iter().zip(row_ys) {
        let active_col = if info.hot { HOT_RED } else { *bar_col };
        // Left label + Right value on top sub-row
        draw_dot_text_5x7_left(&mut canvas, info.short_label, 96.0, y - 14.0, 4.2, shape, active_col, false);
        draw_dot_text_5x7_right(
            &mut canvas,
            &info.value_ascii,
            384.0,
            y - 14.0,
            4.6,
            shape,
            if info.hot { HOT_RED } else { pal.primary },
            true,
        );
        // Full-width 22-dot LED bar directly underneath
        draw_dot_bar(&mut canvas, C, y + 16.0, 22, 13.0, 3.8, info.fraction, shape, active_col, pal.track);
    }

    draw_dot_divider(&mut canvas, C, 358.0, 21, 9.5, shape, pal.track, pal.accent);

    // Footer: custom text or date
    if !config.custom_text.is_empty() {
        draw_custom_banner(text, &mut canvas, &config.custom_text, C, 396.0, 4.4, shape, pal.secondary);
    } else {
        let date = format_date_ascii(now);
        draw_dot_text_5x7(&mut canvas, &date, C, 396.0, 4.4, shape, pal.secondary, false);
    }

    canvas
}

// ============================================================================
// Primitives: Anti-aliased SDF Dot Blitter & Matrix Helpers
// ============================================================================

fn draw_matrix_substrate(canvas: &mut Pixmap, pitch: f32, max_r: f32, dot_r: f32, shape: DotShape, color: ColorU8) {
    let steps = (max_r / pitch).ceil() as i32;
    let max_r2 = max_r * max_r;
    for gy in -steps..=steps {
        let dy = (gy as f32 + 0.5) * pitch;
        for gx in -steps..=steps {
            let dx = (gx as f32 + 0.5) * pitch;
            if dx * dx + dy * dy <= max_r2 {
                draw_dot(canvas, C + dx, C + dy, dot_r, shape, color, false);
            }
        }
    }
}

fn draw_dot_divider(canvas: &mut Pixmap, cx: f32, y: f32, count: usize, step: f32, shape: DotShape, track: ColorU8, accent: ColorU8) {
    let half = (count.saturating_sub(1) as f32 * step) / 2.0;
    let mid = count / 2;
    for i in 0..count {
        let x = cx - half + i as f32 * step;
        let is_mid = i == mid;
        draw_dot(canvas, x, y, if is_mid { 3.2 } else { 1.8 }, shape, if is_mid { accent } else { track }, is_mid);
    }
}

fn draw_dot_bar(
    canvas: &mut Pixmap,
    cx: f32,
    y: f32,
    count: usize,
    step: f32,
    dot_r: f32,
    fraction: f32,
    shape: DotShape,
    active_col: ColorU8,
    track: ColorU8,
) {
    let half = (count.saturating_sub(1) as f32 * step) / 2.0;
    let lit = if fraction > 0.005 {
        ((fraction.clamp(0.0, 1.0) * count as f32).round() as usize).clamp(1, count)
    } else {
        0
    };
    for i in 0..count {
        let x = cx - half + i as f32 * step;
        let on = i < lit;
        draw_dot(canvas, x, y, if on { dot_r } else { dot_r * 0.72 }, shape, if on { active_col } else { track }, on);
    }
}

fn draw_custom_banner(
    text: &mut TextRenderer,
    canvas: &mut Pixmap,
    msg: &str,
    cx: f32,
    cy: f32,
    pitch: f32,
    shape: DotShape,
    color: ColorU8,
) {
    if is_dot_ascii(msg) {
        let up = msg.to_ascii_uppercase();
        let trimmed: String = up.chars().take(14).collect();
        draw_dot_text_5x7(canvas, &trimmed, cx, cy, pitch, shape, color, false);
    } else {
        text.draw_centered(
            canvas,
            msg,
            cx,
            cy,
            &TextStyle { size: 22.0, weight: Weight::BOLD, color, ..TextStyle::default() },
        );
    }
}

fn is_dot_ascii(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii() || c == '°')
}

fn format_date_ascii(now: &SYSTEMTIME) -> String {
    const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    format!("{:02}.{:02} {}", now.wMonth, now.wDay, DAYS[now.wDayOfWeek as usize % 7])
}

/// Draws a single anti-aliased LED dot (Circle, Rounded Square, or Hexagon) with optional subtle bloom glow.
fn draw_dot(canvas: &mut Pixmap, cx: f32, cy: f32, r: f32, shape: DotShape, color: ColorU8, glow: bool) {
    let pad = if glow { r + 3.2 } else { r + 1.2 };
    let x0 = (cx - pad).floor().max(0.0) as i32;
    let x1 = (cx + pad).ceil().min((SIZE - 1) as f32) as i32;
    let y0 = (cy - pad).floor().max(0.0) as i32;
    let y1 = (cy + pad).ceil().min((SIZE - 1) as f32) as i32;

    let pixels = canvas.pixels_mut();
    let cr = color.red() as u32;
    let cg = color.green() as u32;
    let cb = color.blue() as u32;

    for py in y0..=y1 {
        let dy = py as f32 + 0.5 - cy;
        let row_off = (py as u32 * SIZE) as usize;
        for px in x0..=x1 {
            let dx = px as f32 + 0.5 - cx;
            let dist = match shape {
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
                    // Pointy-top regular hexagon SDF
                    let ax = dx.abs();
                    let ay = dy.abs();
                    (ax * 0.866_025_4 + ay * 0.5).max(ay) - r * 0.92
                }
            };

            let alpha = if dist <= -0.5 {
                255u32
            } else if dist < 0.7 {
                ((0.7 - dist) / 1.2 * 255.0).clamp(0.0, 255.0) as u32
            } else if glow && dist < 2.6 {
                let g = (1.0 - (dist - 0.7) / 1.9).clamp(0.0, 1.0);
                (g * g * 68.0) as u32
            } else {
                0
            };

            if alpha == 0 {
                continue;
            }
            let idx = row_off + px as usize;
            let dst = pixels[idx];
            if alpha == 255 {
                pixels[idx] = PremultipliedColorU8::from_rgba(cr as u8, cg as u8, cb as u8, 255).expect("opaque");
            } else {
                let inv = 255 - alpha;
                let nr = ((cr * alpha + dst.red() as u32 * inv + 127) / 255) as u8;
                let ng = ((cg * alpha + dst.green() as u32 * inv + 127) / 255) as u8;
                let nb = ((cb * alpha + dst.blue() as u32 * inv + 127) / 255) as u8;
                pixels[idx] = PremultipliedColorU8::from_rgba(nr, ng, nb, 255).expect("opaque");
            }
        }
    }
}

// ============================================================================
// Dot-Matrix Fonts: 5x7 Ndot-Style & 3x5 Compact Matrix
// ============================================================================

fn glyph_5x7(ch: char) -> (u8, [u8; 7]) {
    // Each row uses bits 4..0 (MSB left -> bit 4 is col 0 for width=5).
    match ch.to_ascii_uppercase() {
        '0' => (5, [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
        '1' => (4, [0b0010, 0b0110, 0b0010, 0b0010, 0b0010, 0b0010, 0b0111]),
        '2' => (5, [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111]),
        '3' => (5, [0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110]),
        '4' => (5, [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010]),
        '5' => (5, [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110]),
        '6' => (5, [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110]),
        '7' => (5, [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000]),
        '8' => (5, [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110]),
        '9' => (5, [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100]),
        'A' => (5, [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001]),
        'B' => (5, [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110]),
        'C' => (5, [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110]),
        'D' => (5, [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110]),
        'E' => (5, [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111]),
        'F' => (5, [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000]),
        'G' => (5, [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110]),
        'H' => (5, [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001]),
        'I' => (3, [0b111, 0b010, 0b010, 0b010, 0b010, 0b010, 0b111]),
        'J' => (5, [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100]),
        'K' => (5, [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001]),
        'L' => (5, [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111]),
        'M' => (5, [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001]),
        'N' => (5, [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001]),
        'O' => (5, [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
        'P' => (5, [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000]),
        'Q' => (5, [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101]),
        'R' => (5, [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001]),
        'S' => (5, [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110]),
        'T' => (5, [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100]),
        'U' => (5, [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
        'V' => (5, [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100]),
        'W' => (5, [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001]),
        'X' => (5, [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001]),
        'Y' => (5, [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100]),
        'Z' => (5, [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111]),
        ':' => (2, [0b00, 0b11, 0b11, 0b00, 0b11, 0b11, 0b00]),
        '.' => (2, [0b00, 0b00, 0b00, 0b00, 0b00, 0b11, 0b11]),
        '-' => (4, [0b0000, 0b0000, 0b0000, 0b1111, 0b0000, 0b0000, 0b0000]),
        '+' => (5, [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000]),
        '/' => (5, [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000]),
        '%' => (5, [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011]),
        '°' => (3, [0b010, 0b101, 0b010, 0b000, 0b000, 0b000, 0b000]),
        '!' => (2, [0b11, 0b11, 0b11, 0b11, 0b00, 0b11, 0b11]),
        ' ' => (3, [0; 7]),
        _ => (4, [0b0110, 0b1001, 0b0010, 0b0100, 0b0000, 0b0100, 0b0000]),
    }
}

fn glyph_3x5(ch: char) -> (u8, [u8; 5]) {
    match ch.to_ascii_uppercase() {
        '0' => (3, [0b111, 0b101, 0b101, 0b101, 0b111]),
        '1' => (3, [0b010, 0b110, 0b010, 0b010, 0b111]),
        '2' => (3, [0b111, 0b001, 0b111, 0b100, 0b111]),
        '3' => (3, [0b111, 0b001, 0b111, 0b001, 0b111]),
        '4' => (3, [0b101, 0b101, 0b111, 0b001, 0b001]),
        '5' => (3, [0b111, 0b100, 0b111, 0b001, 0b111]),
        '6' => (3, [0b111, 0b100, 0b111, 0b101, 0b111]),
        '7' => (3, [0b111, 0b001, 0b001, 0b010, 0b010]),
        '8' => (3, [0b111, 0b101, 0b111, 0b101, 0b111]),
        '9' => (3, [0b111, 0b101, 0b111, 0b001, 0b111]),
        'A' => (3, [0b010, 0b101, 0b111, 0b101, 0b101]),
        'B' => (3, [0b110, 0b101, 0b110, 0b101, 0b110]),
        'C' => (3, [0b111, 0b100, 0b100, 0b100, 0b111]),
        'D' => (3, [0b110, 0b101, 0b101, 0b101, 0b110]),
        'E' => (3, [0b111, 0b100, 0b110, 0b100, 0b111]),
        'F' => (3, [0b111, 0b100, 0b110, 0b100, 0b100]),
        'G' => (3, [0b111, 0b100, 0b101, 0b101, 0b111]),
        'H' => (3, [0b101, 0b101, 0b111, 0b101, 0b101]),
        'I' => (3, [0b111, 0b010, 0b010, 0b010, 0b111]),
        'J' => (3, [0b001, 0b001, 0b001, 0b101, 0b111]),
        'K' => (3, [0b101, 0b101, 0b110, 0b101, 0b101]),
        'L' => (3, [0b100, 0b100, 0b100, 0b100, 0b111]),
        'M' => (5, [0b10001, 0b11011, 0b10101, 0b10001, 0b10001]),
        'N' => (4, [0b1001, 0b1101, 0b1011, 0b1001, 0b1001]),
        'O' => (3, [0b111, 0b101, 0b101, 0b101, 0b111]),
        'P' => (3, [0b111, 0b101, 0b111, 0b100, 0b100]),
        'Q' => (3, [0b111, 0b101, 0b101, 0b111, 0b001]),
        'R' => (3, [0b110, 0b101, 0b110, 0b101, 0b101]),
        'S' => (3, [0b111, 0b100, 0b111, 0b001, 0b111]),
        'T' => (3, [0b111, 0b010, 0b010, 0b010, 0b010]),
        'U' => (3, [0b101, 0b101, 0b101, 0b101, 0b111]),
        'V' => (3, [0b101, 0b101, 0b101, 0b101, 0b010]),
        'W' => (5, [0b10001, 0b10001, 0b10101, 0b11011, 0b10001]),
        'X' => (3, [0b101, 0b101, 0b010, 0b101, 0b101]),
        'Y' => (3, [0b101, 0b101, 0b010, 0b010, 0b010]),
        'Z' => (3, [0b111, 0b001, 0b010, 0b100, 0b111]),
        ':' => (1, [0b0, 0b1, 0b0, 0b1, 0b0]),
        '.' => (1, [0b0, 0b0, 0b0, 0b0, 0b1]),
        '-' => (3, [0b000, 0b000, 0b111, 0b000, 0b000]),
        '/' => (3, [0b001, 0b001, 0b010, 0b100, 0b100]),
        '%' => (3, [0b101, 0b001, 0b010, 0b100, 0b101]),
        '°' => (2, [0b11, 0b11, 0b00, 0b00, 0b00]),
        ' ' => (2, [0; 5]),
        _ => (3, [0b111, 0b001, 0b010, 0b000, 0b010]),
    }
}

fn measure_5x7_cols(text: &str) -> usize {
    let mut cols = 0usize;
    let mut first = true;
    for ch in text.chars() {
        let (w, _) = glyph_5x7(ch);
        if !first {
            cols += 1;
        }
        cols += w as usize;
        first = false;
    }
    cols
}

fn draw_dot_text_5x7(canvas: &mut Pixmap, text: &str, cx: f32, cy: f32, pitch: f32, shape: DotShape, color: ColorU8, glow: bool) {
    let total_cols = measure_5x7_cols(text);
    if total_cols == 0 {
        return;
    }
    let start_x = cx - ((total_cols as f32 - 1.0) * pitch) / 2.0;
    draw_dot_text_5x7_at(canvas, text, start_x, cy, pitch, shape, color, glow);
}

fn draw_dot_text_5x7_left(canvas: &mut Pixmap, text: &str, left_x: f32, cy: f32, pitch: f32, shape: DotShape, color: ColorU8, glow: bool) {
    draw_dot_text_5x7_at(canvas, text, left_x, cy, pitch, shape, color, glow);
}

fn draw_dot_text_5x7_right(canvas: &mut Pixmap, text: &str, right_x: f32, cy: f32, pitch: f32, shape: DotShape, color: ColorU8, glow: bool) {
    let total_cols = measure_5x7_cols(text);
    if total_cols == 0 {
        return;
    }
    let start_x = right_x - (total_cols as f32 - 1.0) * pitch;
    draw_dot_text_5x7_at(canvas, text, start_x, cy, pitch, shape, color, glow);
}

fn draw_dot_text_5x7_at(canvas: &mut Pixmap, text: &str, start_x: f32, cy: f32, pitch: f32, shape: DotShape, color: ColorU8, glow: bool) {
    let start_y = cy - 3.0 * pitch;
    let r = (pitch * 0.37).max(1.5);
    let mut col = 0usize;
    for ch in text.chars() {
        let (w, rows) = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for cx_i in 0..w as usize {
                let mask = 1u8 << (w as usize - 1 - cx_i);
                if bits & mask != 0 {
                    draw_dot(
                        canvas,
                        start_x + (col + cx_i) as f32 * pitch,
                        start_y + ry as f32 * pitch,
                        r,
                        shape,
                        color,
                        glow,
                    );
                }
            }
        }
        col += w as usize + 1;
    }
}

/// Draws `HH:MM` with a distinct accent color for the colon `:`.
fn draw_dot_clock_5x7(
    canvas: &mut Pixmap,
    hh: &str,
    mm: &str,
    cx: f32,
    cy: f32,
    pitch: f32,
    shape: DotShape,
    digit_col: ColorU8,
    colon_col: ColorU8,
) {
    let full = format!("{hh}:{mm}");
    let total_cols = measure_5x7_cols(&full);
    let start_x = cx - ((total_cols as f32 - 1.0) * pitch) / 2.0;
    let start_y = cy - 3.0 * pitch;
    let r = pitch * 0.38;
    let mut col = 0usize;
    for ch in full.chars() {
        let (w, rows) = glyph_5x7(ch);
        let is_colon = ch == ':';
        let color = if is_colon { colon_col } else { digit_col };
        for (ry, &bits) in rows.iter().enumerate() {
            for cx_i in 0..w as usize {
                let mask = 1u8 << (w as usize - 1 - cx_i);
                if bits & mask != 0 {
                    draw_dot(
                        canvas,
                        start_x + (col + cx_i) as f32 * pitch,
                        start_y + ry as f32 * pitch,
                        r,
                        shape,
                        color,
                        true,
                    );
                }
            }
        }
        col += w as usize + 1;
    }
}

fn stamp_text_5x7_centered(
    text: &str,
    center_col: i32,
    top_row: i32,
    color: ColorU8,
    glow: bool,
    set_cell: &mut impl FnMut(i32, i32, ColorU8, bool),
) {
    let total_cols = measure_5x7_cols(text) as i32;
    let mut x = center_col - total_cols / 2;
    for ch in text.chars() {
        let (w, rows) = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for cx_i in 0..w as usize {
                let mask = 1u8 << (w as usize - 1 - cx_i);
                if bits & mask != 0 {
                    set_cell(x + cx_i as i32, top_row + ry as i32, color, glow);
                }
            }
        }
        x += w as i32 + 1;
    }
}

fn stamp_text_3x5_centered(
    text: &str,
    center_col: i32,
    top_row: i32,
    color: ColorU8,
    glow: bool,
    set_cell: &mut impl FnMut(i32, i32, ColorU8, bool),
) {
    let mut total_cols = 0i32;
    for (i, ch) in text.chars().enumerate() {
        let (w, _) = glyph_3x5(ch);
        if i > 0 {
            total_cols += 1;
        }
        total_cols += w as i32;
    }
    let mut x = center_col - total_cols / 2;
    for ch in text.chars() {
        let (w, rows) = glyph_3x5(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for cx_i in 0..w as usize {
                let mask = 1u8 << (w as usize - 1 - cx_i);
                if bits & mask != 0 {
                    set_cell(x + cx_i as i32, top_row + ry as i32, color, glow);
                }
            }
        }
        x += w as i32 + 1;
    }
}

// ============================================================================
// 11x11 Pixel Icons (Atmos II CM Hexagon, CoomaBear, Nothing Glyph, Microchip)
// Legend: '.' = off, '1' = primary, '2' = accent, '3' = accent2
// ============================================================================

const ICON_HEXAGON: [&str; 11] = [
    "...22222...",
    "..22...22..",
    ".22.333.22.",
    "22.3...3.22",
    "2..3.1.3..2",
    "2..31113..2",
    "2..3.1.3..2",
    "22.3...3.22",
    ".22.333.22.",
    "..22...22..",
    "...22222...",
];

const ICON_COOMABEAR: [&str; 11] = [
    ".222...222.",
    ".212222212.",
    ".211111112.",
    ".211111112.",
    ".213111312.",
    ".213121312.",
    ".211111112.",
    ".211222112.",
    ".211111112.",
    "..2222222..",
    "...........",
];

const ICON_NOTHING: [&str; 11] = [
    "...11111...",
    ".11.....11.",
    ".1..222..1.",
    "1..2...2..1",
    "1.2..2..2.1",
    "1.2.222.2.1",
    "1.2..2..2.1",
    "1..2...2..1",
    ".1..222..1.",
    ".11.....11.",
    "...11111...",
];

const ICON_CHIP: [&str; 11] = [
    "..3..3..3..",
    "..2222222..",
    "32111111123",
    ".21.....12.",
    ".21.222.12.",
    "321.232.123",
    ".21.222.12.",
    ".21.....12.",
    "32111111123",
    "..2222222..",
    "..3..3..3..",
];

fn icon_pattern(icon_id: u8) -> Option<&'static [&'static str; 11]> {
    match icon_id {
        0 => Some(&ICON_HEXAGON),
        1 => Some(&ICON_COOMABEAR),
        2 => Some(&ICON_NOTHING),
        3 => Some(&ICON_CHIP),
        _ => None,
    }
}

fn stamp_icon_on_grid(
    icon_id: u8,
    x0: i32,
    y0: i32,
    pal: PixelPalette,
    set_cell: &mut impl FnMut(i32, i32, ColorU8, bool),
) {
    let Some(pat) = icon_pattern(icon_id) else { return };
    for (ry, row) in pat.iter().enumerate() {
        for (rx, ch) in row.bytes().enumerate() {
            let col = match ch {
                b'1' => Some((pal.primary, true)),
                b'2' => Some((pal.accent, true)),
                b'3' => Some((pal.accent2, true)),
                _ => None,
            };
            if let Some((c, glow)) = col {
                set_cell(x0 + rx as i32, y0 + ry as i32, c, glow);
            }
        }
    }
}

fn draw_pixel_icon(canvas: &mut Pixmap, icon_id: u8, cx: f32, cy: f32, pitch: f32, shape: DotShape, pal: PixelPalette) {
    let Some(pat) = icon_pattern(icon_id) else { return };
    let r = (pitch * 0.39).max(1.4);
    let x0 = cx - 5.0 * pitch;
    let y0 = cy - 5.0 * pitch;
    for (ry, row) in pat.iter().enumerate() {
        for (rx, ch) in row.bytes().enumerate() {
            let col = match ch {
                b'1' => Some(pal.primary),
                b'2' => Some(pal.accent),
                b'3' => Some(pal.accent2),
                _ => None,
            };
            if let Some(c) = col {
                draw_dot(canvas, x0 + rx as f32 * pitch, y0 + ry as f32 * pitch, r, shape, c, true);
            }
        }
    }
}

fn local_time() -> SYSTEMTIME {
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    t
}
