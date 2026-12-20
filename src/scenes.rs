//! Procedural vector LCD presets & live overlay renderer.
//! Data slots (Slot 1 / Slot 2) and individual metric toggles (CPU / GPU temp / GPU load / RAM)
//! are completely decoupled. Zero proprietary vendor assets are bundled.

use cosmic_text::Weight;
use tiny_skia::{ColorU8, Pixmap};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

use crate::config::{Config, Metric};
use crate::render::{
    self, SIZE, TextRenderer, TextStyle, draw_fade_fill, draw_gradient_divider, fill_rounded_rect, rgb, rgba,
    stroke_arc, stroke_gradient_arc,
};
use crate::stats::Sample;

const HOT: ColorU8 = rgb(255, 62, 73);
const WHITE: ColorU8 = rgb(248, 248, 252);
const SILVER: ColorU8 = rgb(217, 217, 222);
const TRACK_DARK: ColorU8 = rgb(42, 42, 48);
const C: f32 = SIZE as f32 / 2.0;

/// Procedural radial dot-matrix semicircle/full-ring meter (replaces proprietary PNG ring assets).
fn draw_tick_ring(
    canvas: &mut Pixmap,
    radius: f32,
    start_deg: f32,
    sweep_deg: f32,
    fraction: f32,
    tick_count: usize,
    tick_len: f32,
    tick_width: f32,
    c_start: ColorU8,
    c_end: ColorU8,
    track: ColorU8,
) {
    let frac = fraction.clamp(0.0, 1.0);
    let active = ((tick_count as f32) * frac).round() as usize;
    let step = sweep_deg / tick_count.max(1) as f32;
    let half_w = tick_width / 2.0;
    let mut paint = tiny_skia::Paint::default();
    paint.anti_alias = true;
    for i in 0..tick_count {
        let t = if tick_count > 1 { i as f32 / (tick_count - 1) as f32 } else { 0.0 };
        let deg = start_deg + (i as f32 + 0.5) * step;
        let rad = (deg - 90.0).to_radians();
        let (sin_a, cos_a) = rad.sin_cos();
        let r0 = radius - tick_len / 2.0;
        let r1 = radius + tick_len / 2.0;
        let mut pb = tiny_skia::PathBuilder::new();
        pb.move_to(C + r0 * cos_a - half_w * sin_a, C + r0 * sin_a + half_w * cos_a);
        pb.line_to(C + r1 * cos_a - half_w * sin_a, C + r1 * sin_a + half_w * cos_a);
        pb.line_to(C + r1 * cos_a + half_w * sin_a, C + r1 * sin_a - half_w * cos_a);
        pb.line_to(C + r0 * cos_a + half_w * sin_a, C + r0 * sin_a - half_w * cos_a);
        pb.close();
        let col = if i < active {
            rgb(
                (c_start.red() as f32 + (c_end.red() as f32 - c_start.red() as f32) * t).round() as u8,
                (c_start.green() as f32 + (c_end.green() as f32 - c_start.green() as f32) * t).round() as u8,
                (c_start.blue() as f32 + (c_end.blue() as f32 - c_start.blue() as f32) * t).round() as u8,
            )
        } else {
            track
        };
        paint.set_color_rgba8(col.red(), col.green(), col.blue(), 255);
        if let Some(path) = pb.finish() {
            canvas.fill_path(&path, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
        }
    }
}

/// Procedural radial glow backdrop (replaces proprietary amethyst PNG).
fn draw_glow_backdrop(canvas: &mut Pixmap, inner: ColorU8, outer: ColorU8) {
    let px = canvas.data_mut();
    for y in 0..SIZE {
        let dy = y as f32 - C;
        for x in 0..SIZE {
            let dx = x as f32 - C;
            let dist = (dx * dx + dy * dy).sqrt() / C;
            if dist > 1.0 {
                continue;
            }
            let glow = (1.0 - dist).clamp(0.0, 1.0);
            let ring_glow = (1.0 - ((dist - 0.86) / 0.14).abs()).clamp(0.0, 1.0).powf(2.0);
            let k = (glow * 0.28 + ring_glow * 0.55).clamp(0.0, 1.0);
            let r = (outer.red() as f32 + (inner.red() as f32 - outer.red() as f32) * k).round() as u8;
            let g = (outer.green() as f32 + (inner.green() as f32 - outer.green() as f32) * k).round() as u8;
            let b = (outer.blue() as f32 + (inner.blue() as f32 - outer.blue() as f32) * k).round() as u8;
            let idx = (y * SIZE + x) as usize * 4;
            px[idx] = r;
            px[idx + 1] = g;
            px[idx + 2] = b;
            px[idx + 3] = 255;
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    bg: ColorU8,
    card: ColorU8,
    track: ColorU8,
    dim: ColorU8,
    a_start: ColorU8,
    a_end: ColorU8,
    b_start: ColorU8,
    b_end: ColorU8,
    mem: ColorU8,
}

fn palette(index: u8) -> Palette {
    match index {
        1 => Palette {
            bg: rgb(6, 7, 12),
            card: rgb(20, 20, 28),
            track: rgb(44, 44, 54),
            dim: rgb(164, 168, 184),
            a_start: rgb(0, 239, 228),
            a_end: rgb(0, 163, 255),
            b_start: rgb(255, 0, 139),
            b_end: rgb(151, 71, 255),
            mem: rgb(255, 214, 58),
        },
        2 => Palette {
            bg: rgb(7, 10, 18),
            card: rgb(18, 24, 38),
            track: rgb(38, 46, 64),
            dim: rgb(148, 164, 192),
            a_start: rgb(0, 240, 255),
            a_end: rgb(41, 152, 255),
            b_start: rgb(50, 230, 183),
            b_end: rgb(80, 170, 255),
            mem: rgb(168, 138, 249),
        },
        3 => Palette {
            bg: rgb(14, 8, 9),
            card: rgb(30, 18, 20),
            track: rgb(54, 34, 38),
            dim: rgb(188, 154, 150),
            a_start: rgb(255, 128, 0),
            a_end: rgb(255, 0, 100),
            b_start: rgb(255, 214, 58),
            b_end: rgb(255, 86, 48),
            mem: rgb(255, 156, 110),
        },
        4 => Palette {
            bg: rgb(6, 14, 12),
            card: rgb(16, 30, 26),
            track: rgb(32, 54, 48),
            dim: rgb(142, 180, 168),
            a_start: rgb(0, 240, 229),
            a_end: rgb(0, 198, 150),
            b_start: rgb(174, 255, 2),
            b_end: rgb(0, 198, 150),
            mem: rgb(100, 224, 255),
        },
        5 => Palette {
            bg: rgb(8, 8, 10),
            card: rgb(26, 26, 30),
            track: rgb(50, 50, 56),
            dim: rgb(156, 158, 166),
            a_start: rgb(255, 255, 255),
            a_end: rgb(185, 190, 202),
            b_start: rgb(215, 220, 230),
            b_end: rgb(135, 142, 156),
            mem: rgb(196, 200, 210),
        },
        _ => Palette {
            bg: rgb(5, 5, 8),
            card: rgb(24, 20, 32),
            track: rgb(47, 47, 50),
            dim: rgb(165, 165, 174),
            a_start: rgb(158, 0, 255),
            a_end: rgb(0, 163, 255),
            b_start: rgb(0, 239, 228),
            b_end: rgb(255, 0, 139),
            mem: rgb(202, 74, 232),
        },
    }
}

fn overlay_color(index: u8, pal: Palette) -> ColorU8 {
    match index {
        1 => pal.a_start,
        2 => rgb(0, 239, 228),
        3 => rgb(255, 214, 58),
        4 => rgb(255, 0, 139),
        _ => WHITE,
    }
}

struct MetricReading {
    label: &'static str,
    value: String,
    fraction: f32,
    hot: bool,
}

fn read_metric(metric: Metric, s: &Sample, config: &Config) -> MetricReading {
    match metric {
        Metric::CpuTemp => {
            let hot = s.cpu_temp.is_some_and(|t| t >= config.warn_temp as u32);
            let value = s.cpu_temp.map_or_else(|| "--°C".into(), |t| format!("{t}°C"));
            let fraction = s.cpu_temp.map_or(0.0, |t| (t as f32 / 100.0).clamp(0.0, 1.0));
            MetricReading {
                label: if hot { "CPU 高温" } else { "CPU 温度" },
                value,
                fraction,
                hot,
            }
        }
        Metric::CpuLoad => MetricReading {
            label: "CPU 负载",
            value: format!("{:.0}%", s.cpu_load.clamp(0.0, 100.0)),
            fraction: (s.cpu_load / 100.0).clamp(0.0, 1.0),
            hot: false,
        },
        Metric::GpuTemp => {
            let hot = s.gpu_temp.is_some_and(|t| t >= config.warn_temp as u32);
            let value = s.gpu_temp.map_or_else(|| "--°C".into(), |t| format!("{t}°C"));
            let fraction = s.gpu_temp.map_or(0.0, |t| (t as f32 / 100.0).clamp(0.0, 1.0));
            MetricReading {
                label: if hot { "GPU 高温" } else { "GPU 温度" },
                value,
                fraction,
                hot,
            }
        }
        Metric::GpuLoad => {
            let value = s.gpu_load.map_or_else(|| "--%".into(), |l| format!("{l}%"));
            let fraction = s.gpu_load.map_or(0.0, |l| (l as f32 / 100.0).clamp(0.0, 1.0));
            MetricReading {
                label: "GPU 占用",
                value,
                fraction,
                hot: false,
            }
        }
        Metric::MemLoad => MetricReading {
            label: "内存占用",
            value: format!("{}%", s.mem_load.min(100)),
            fraction: (s.mem_load as f32 / 100.0).clamp(0.0, 1.0),
            hot: false,
        },
    }
}

/// Builds a compact list of independent metric snippets based on user toggles,
/// optionally excluding a metric already displayed as the big hero readout.
fn enabled_aux_parts(s: &Sample, config: &Config, exclude: Option<Metric>) -> Vec<String> {
    let mut parts = Vec::new();
    if config.show_cpu_temp && exclude != Some(Metric::CpuTemp) {
        if let Some(t) = s.cpu_temp {
            parts.push(format!("CPU {t}°C"));
        }
    }
    if config.show_cpu && exclude != Some(Metric::CpuLoad) {
        parts.push(format!("CPU {:.0}%", s.cpu_load));
    }
    if config.show_gpu_temp && exclude != Some(Metric::GpuTemp) {
        if let Some(t) = s.gpu_temp {
            parts.push(format!("GPU {t}°C"));
        }
    }
    if config.show_gpu_load && exclude != Some(Metric::GpuLoad) {
        if let Some(l) = s.gpu_load {
            parts.push(format!("显卡 {l}%"));
        }
    }
    if config.show_mem && exclude != Some(Metric::MemLoad) {
        parts.push(format!("MEM {}%", s.mem_load));
    }
    parts
}

fn any_temp_hot(s: &Sample, config: &Config) -> bool {
    (config.show_gpu_temp && s.gpu_temp.is_some_and(|t| t >= config.warn_temp as u32))
        || (config.show_cpu_temp && s.cpu_temp.is_some_and(|t| t >= config.warn_temp as u32))
}

fn format_time(now: &SYSTEMTIME) -> String {
    format!("{:02}:{:02}", now.wHour, now.wMinute)
}

fn format_date_zh(now: &SYSTEMTIME) -> String {
    const DAYS: [&str; 7] = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
    format!("{}月{:02}日 {}", now.wMonth, now.wDay, DAYS[now.wDayOfWeek as usize % 7])
}

/// Official MasterCTRL digital clock style: pure black ground + neon seconds ring + Rubik Bold time.
pub fn clock(text: &mut TextRenderer, config: &Config) -> Pixmap {
    let now = local_time();
    let pal = palette(config.theme_index);
    let mut canvas = render::new_canvas(rgb(0, 0, 0));

    stroke_arc(&mut canvas, C, C, 210.0, 0.0, 360.0, 8.0, pal.track);
    let sec_sweep = (now.wSecond as f32 * 6.0).max(3.0);
    stroke_gradient_arc(&mut canvas, C, C, 210.0, 0.0, sec_sweep, 8.0, pal.b_start, pal.b_end);

    if !config.custom_text.is_empty() {
        text.draw_centered(
            &mut canvas,
            &config.custom_text,
            C,
            C - 116.0,
            &TextStyle { size: 26.0, weight: Weight::BOLD, color: pal.mem, ..TextStyle::default() },
        );
    }

    let time = format_time(&now);
    text.draw_centered(
        &mut canvas,
        &time,
        C,
        C - 14.0,
        &TextStyle { size: 118.0, weight: Weight::BOLD, color: WHITE, ..TextStyle::default() },
    );

    draw_gradient_divider(&mut canvas, C, C + 48.0, 180.0, 2.0, pal.b_start, pal.b_end);

    let date = format_date_zh(&now);
    text.draw_centered(
        &mut canvas,
        &date,
        C,
        C + 86.0,
        &TextStyle { size: 30.0, weight: Weight::NORMAL, color: SILVER, ..TextStyle::default() },
    );

    let sec = format!("{:02}", now.wSecond);
    text.draw_centered(
        &mut canvas,
        &sec,
        C,
        C + 140.0,
        &TextStyle { size: 26.0, weight: Weight::BOLD, color: pal.b_start, ..TextStyle::default() },
    );
    canvas
}

/// 6 Official Cooler Master MasterCTRL LCD Dashboard Presets.
pub fn system(text: &mut TextRenderer, s: &Sample, config: &Config) -> Pixmap {
    match config.layout_style {
        1 => preset_magical_amethyst(text, s, config),
        2 => preset_hex_spectrum(text, s, config),
        3 => preset_dot_matrix_bar(text, s, config),
        4 => preset_double_circle(text, s, config),
        5 => preset_fade_fill(text, s, config),
        _ => preset_tech_spectrum(text, s, config),
    }
}

/// Preset 0: 「科技光谱」(双指标 — 左半环=槽1, 右半环=槽2, 对称从底向上亮起，纯矢量绘制)
fn preset_tech_spectrum(text: &mut TextRenderer, s: &Sample, config: &Config) -> Pixmap {
    let pal = palette(config.theme_index);
    let mut canvas = render::new_canvas(pal.bg);

    let m1 = Metric::from_u8(config.slot1_metric);
    let m2 = Metric::from_u8(config.slot2_metric);
    let r1 = read_metric(m1, s, config);
    let r2 = read_metric(m2, s, config);

    stroke_arc(&mut canvas, C, C, 224.0, 0.0, 360.0, 2.0, rgba(151, 71, 255, 65));
    // Left semicircle: bottom (180°) sweeping clockwise up to top (360°) = Slot 1
    draw_tick_ring(
        &mut canvas,
        196.0,
        180.0,
        176.0,
        r1.fraction.max(0.05),
        48,
        24.0,
        4.5,
        if r1.hot { HOT } else { pal.b_start },
        if r1.hot { rgb(255, 140, 60) } else { pal.a_end },
        pal.track,
    );
    // Right semicircle: bottom (180°) sweeping counter-clockwise up to top (0°) = Slot 2
    draw_tick_ring(
        &mut canvas,
        196.0,
        180.0,
        -176.0,
        r2.fraction.max(0.05),
        48,
        24.0,
        4.5,
        if r2.hot { HOT } else { pal.a_start },
        if r2.hot { rgb(255, 140, 60) } else { pal.b_end },
        pal.track,
    );

    stroke_arc(&mut canvas, C, C, 180.0, 0.0, 360.0, 1.5, rgba(255, 255, 255, 24));

    if !config.custom_text.is_empty() {
        text.draw_centered(
            &mut canvas,
            &config.custom_text,
            C,
            96.0,
            &TextStyle { size: 20.0, weight: Weight::BOLD, color: pal.mem, ..TextStyle::default() },
        );
    } else if config.show_clock {
        text.draw_centered(
            &mut canvas,
            &format_time(&local_time()),
            C,
            96.0,
            &TextStyle { size: 22.0, weight: Weight::BOLD, color: pal.dim, ..TextStyle::default() },
        );
    }

    // Upper zone: Slot 1 (identical typography size as Slot 2, symmetric around center divider)
    let c1 = if r1.hot { HOT } else { pal.b_start };
    text.draw_centered(
        &mut canvas,
        r1.label,
        C,
        138.0,
        &TextStyle { size: 21.0, weight: Weight::BOLD, color: c1, ..TextStyle::default() },
    );
    text.draw_centered(
        &mut canvas,
        &r1.value,
        C,
        188.0,
        &TextStyle { size: 60.0, weight: Weight::BOLD, color: if r1.hot { HOT } else { WHITE }, ..TextStyle::default() },
    );

    let c2 = if r2.hot { HOT } else { pal.a_start };
    draw_gradient_divider(&mut canvas, C, C, 244.0, 2.5, c1, c2);

    // Lower zone: Slot 2 (identical typography size as Slot 1)
    text.draw_centered(
        &mut canvas,
        r2.label,
        C,
        270.0,
        &TextStyle { size: 21.0, weight: Weight::BOLD, color: c2, ..TextStyle::default() },
    );
    text.draw_centered(
        &mut canvas,
        &r2.value,
        C,
        320.0,
        &TextStyle { size: 60.0, weight: Weight::BOLD, color: if r2.hot { HOT } else { WHITE }, ..TextStyle::default() },
    );

    // Bottom auxiliary pill (avoid repeating Slot 1 / Slot 2)
    let pill_text = if config.show_mem && m1 != Metric::MemLoad && m2 != Metric::MemLoad {
        format!("MEM {}% · {:.1}G", s.mem_load, s.mem_used_gb)
    } else if config.show_clock && !config.custom_text.is_empty() {
        format_time(&local_time())
    } else {
        let mut aux = Vec::new();
        if config.show_cpu_temp && m1 != Metric::CpuTemp && m2 != Metric::CpuTemp && let Some(t) = s.cpu_temp {
            aux.push(format!("CPU {t}°C"));
        }
        if config.show_cpu && m1 != Metric::CpuLoad && m2 != Metric::CpuLoad {
            aux.push(format!("CPU {:.0}%", s.cpu_load));
        }
        if config.show_gpu_temp && m1 != Metric::GpuTemp && m2 != Metric::GpuTemp && let Some(t) = s.gpu_temp {
            aux.push(format!("GPU {t}°C"));
        }
        if config.show_gpu_load && m1 != Metric::GpuLoad && m2 != Metric::GpuLoad && let Some(l) = s.gpu_load {
            aux.push(format!("显卡 {l}%"));
        }
        aux.into_iter().take(2).collect::<Vec<_>>().join(" · ")
    };
    if !pill_text.is_empty() {
        fill_rounded_rect(&mut canvas, C - 98.0, 366.0, 196.0, 32.0, 16.0, pal.card);
        text.draw_centered(
            &mut canvas,
            &pill_text,
            C,
            382.0,
            &TextStyle { size: 18.0, weight: Weight::BOLD, color: SILVER, ..TextStyle::default() },
        );
    }

    canvas
}

/// Preset 1: 「幻紫水晶」(单指标主显示跟随槽1 + 底部独立副指标胶囊，纯程序渐变光晕)
fn preset_magical_amethyst(text: &mut TextRenderer, s: &Sample, config: &Config) -> Pixmap {
    let pal = palette(config.theme_index);
    let mut canvas = render::new_canvas(pal.bg);
    draw_glow_backdrop(&mut canvas, pal.b_end, pal.bg);

    let m1 = Metric::from_u8(config.slot1_metric);
    let r1 = read_metric(m1, s, config);
    stroke_gradient_arc(
        &mut canvas,
        C,
        C,
        204.0,
        -135.0,
        270.0 * r1.fraction.max(0.04),
        10.0,
        if r1.hot { HOT } else { pal.b_start },
        if r1.hot { rgb(255, 140, 50) } else { pal.a_start },
    );

    let top_label = if !config.custom_text.is_empty() {
        config.custom_text.clone()
    } else if config.show_clock {
        format_time(&local_time())
    } else {
        "ATMOS LCD".into()
    };
    text.draw_centered_shadow(
        &mut canvas,
        &top_label,
        C,
        74.0,
        &TextStyle { size: 24.0, weight: Weight::BOLD, color: rgb(180, 198, 255), ..TextStyle::default() },
    );

    text.draw_centered_shadow(
        &mut canvas,
        r1.label,
        C,
        134.0,
        &TextStyle { size: 22.0, weight: Weight::BOLD, color: if r1.hot { HOT } else { rgb(0, 239, 228) }, ..TextStyle::default() },
    );
    text.draw_centered_shadow(
        &mut canvas,
        &r1.value,
        C,
        212.0,
        &TextStyle { size: 108.0, weight: Weight::BOLD, color: if r1.hot { HOT } else { WHITE }, ..TextStyle::default() },
    );

    let parts = enabled_aux_parts(s, config, Some(m1));
    if !parts.is_empty() {
        let strip = parts.into_iter().take(3).collect::<Vec<_>>().join("  ·  ");
        fill_rounded_rect(&mut canvas, C - 172.0, 294.0, 344.0, 44.0, 22.0, rgba(6, 10, 28, 185));
        text.draw_centered(
            &mut canvas,
            &strip,
            C,
            316.0,
            &TextStyle { size: 21.0, weight: Weight::BOLD, color: WHITE, ..TextStyle::default() },
        );
    }

    if config.show_clock && !config.custom_text.is_empty() {
        text.draw_centered_shadow(
            &mut canvas,
            &format_time(&local_time()),
            C,
            382.0,
            &TextStyle { size: 26.0, weight: Weight::BOLD, color: pal.b_start, ..TextStyle::default() },
        );
    }

    canvas
}

/// Preset 2: 官方「六边形光谱」(外框进度跟随槽1 + 内部展示所有独立开启的指标)
fn preset_hex_spectrum(text: &mut TextRenderer, s: &Sample, config: &Config) -> Pixmap {
    let pal = palette(config.theme_index);
    let mut canvas = render::new_canvas(pal.bg);

    let m1 = Metric::from_u8(config.slot1_metric);
    let r1 = read_metric(m1, s, config);

    stroke_arc(&mut canvas, C, C, 224.0, 0.0, 360.0, 2.0, rgba(151, 71, 255, 55));
    draw_tick_ring(
        &mut canvas,
        196.0,
        0.0,
        360.0,
        r1.fraction.max(0.05),
        72,
        28.0,
        6.0,
        if r1.hot { HOT } else { pal.a_start },
        if r1.hot { rgb(255, 140, 40) } else { pal.b_start },
        TRACK_DARK,
    );

    if !config.custom_text.is_empty() {
        text.draw_centered(
            &mut canvas,
            &config.custom_text,
            C,
            52.0,
            &TextStyle { size: 22.0, weight: Weight::BOLD, color: pal.mem, ..TextStyle::default() },
        );
    } else if config.show_clock {
        text.draw_centered(
            &mut canvas,
            &format_time(&local_time()),
            C,
            52.0,
            &TextStyle { size: 24.0, weight: Weight::BOLD, color: pal.dim, ..TextStyle::default() },
        );
    }

    let mut rows: Vec<(&str, String, ColorU8)> = Vec::new();
    if config.show_cpu_temp {
        let hot = s.cpu_temp.is_some_and(|t| t >= config.warn_temp as u32);
        let val = s.cpu_temp.map_or_else(|| "--°C".into(), |t| format!("{t}°C"));
        rows.push((if hot { "CPU 高温" } else { "CPU 温度" }, val, if hot { HOT } else { pal.b_start }));
    }
    if config.show_cpu {
        rows.push(("CPU 负载", format!("{:.0}%", s.cpu_load), pal.a_end));
    }
    if config.show_gpu_temp {
        let hot = s.gpu_temp.is_some_and(|t| t >= config.warn_temp as u32);
        let val = s.gpu_temp.map_or_else(|| "--°C".into(), |t| format!("{t}°C"));
        rows.push((if hot { "GPU 高温" } else { "GPU 温度" }, val, if hot { HOT } else { pal.a_start }));
    }
    if config.show_gpu_load {
        let val = s.gpu_load.map_or_else(|| "--%".into(), |l| format!("{l}%"));
        rows.push(("GPU 占用", val, pal.b_end));
    }
    if config.show_mem {
        rows.push(("内存占用", format!("{}% · {:.0}G", s.mem_load, s.mem_used_gb), pal.mem));
    }
    if rows.is_empty() {
        rows.push((r1.label, r1.value.clone(), pal.b_start));
    }

    let count = rows.len();
    let step = if count >= 5 { 38.0 } else if count == 4 { 44.0 } else { 56.0 };
    let val_size = if count >= 5 { 24.0 } else if count == 4 { 26.0 } else { 32.0 };
    let lbl_size = if count >= 5 { 18.0 } else if count == 4 { 19.0 } else { 22.0 };
    let start_y = C - (count.saturating_sub(1) as f32 * step) / 2.0;
    for (i, (label, val, col)) in rows.iter().enumerate() {
        let y = start_y + i as f32 * step;
        text.draw_left(
            &mut canvas,
            label,
            106.0,
            y,
            &TextStyle { size: lbl_size, weight: Weight::BOLD, color: *col, ..TextStyle::default() },
        );
        text.draw_right(
            &mut canvas,
            val,
            374.0,
            y,
            &TextStyle { size: val_size, weight: Weight::BOLD, color: WHITE, ..TextStyle::default() },
        );
    }

    if config.show_clock && !config.custom_text.is_empty() {
        text.draw_centered(
            &mut canvas,
            &format_time(&local_time()),
            C,
            426.0,
            &TextStyle { size: 24.0, weight: Weight::BOLD, color: pal.dim, ..TextStyle::default() },
        );
    }

    canvas
}

/// Preset 3: 官方「点阵霓虹」(三排点阵弧与主数值跟随槽1 + 独立副指标行)
fn preset_dot_matrix_bar(text: &mut TextRenderer, s: &Sample, config: &Config) -> Pixmap {
    let pal = palette(config.theme_index);
    let mut canvas = render::new_canvas(rgb(4, 4, 7));

    let m1 = Metric::from_u8(config.slot1_metric);
    let r1 = read_metric(m1, s, config);

    let c_start = if r1.hot { HOT } else { pal.a_start };
    let c_end = if r1.hot { rgb(255, 140, 40) } else { pal.b_start };
    draw_tick_ring(&mut canvas, 204.0, 100.0, 160.0, r1.fraction.max(0.05), 32, 10.0, 6.0, c_start, c_end, TRACK_DARK);
    draw_tick_ring(&mut canvas, 186.0, 100.0, 160.0, r1.fraction.max(0.05), 28, 10.0, 6.0, c_start, c_end, TRACK_DARK);
    draw_tick_ring(&mut canvas, 168.0, 100.0, 160.0, r1.fraction.max(0.05), 24, 10.0, 6.0, c_start, c_end, TRACK_DARK);

    if config.show_clock {
        text.draw_centered(
            &mut canvas,
            &format_time(&local_time()),
            C,
            78.0,
            &TextStyle { size: 28.0, weight: Weight::BOLD, color: pal.dim, ..TextStyle::default() },
        );
    }

    text.draw_centered(
        &mut canvas,
        r1.label,
        C,
        136.0,
        &TextStyle { size: 24.0, weight: Weight::BOLD, color: if r1.hot { HOT } else { rgb(0, 239, 228) }, ..TextStyle::default() },
    );
    text.draw_centered(
        &mut canvas,
        &r1.value,
        C,
        210.0,
        &TextStyle { size: 104.0, weight: Weight::BOLD, color: if r1.hot { HOT } else { WHITE }, ..TextStyle::default() },
    );

    let sub = enabled_aux_parts(s, config, Some(m1));
    if !sub.is_empty() {
        text.draw_centered(
            &mut canvas,
            &sub.into_iter().take(3).collect::<Vec<_>>().join(" · "),
            C,
            292.0,
            &TextStyle { size: 21.0, weight: Weight::BOLD, color: SILVER, ..TextStyle::default() },
        );
    }

    if !config.custom_text.is_empty() {
        text.draw_centered(
            &mut canvas,
            &config.custom_text,
            C,
            344.0,
            &TextStyle { size: 22.0, weight: Weight::BOLD, color: pal.mem, ..TextStyle::default() },
        );
    }

    canvas
}

/// Preset 4: 官方「酷冷双环」(外环=槽1, 内环=槽2, 精确贴合原厂 SVG 轨道起止角度 -132°..+132°)
fn preset_double_circle(text: &mut TextRenderer, s: &Sample, config: &Config) -> Pixmap {
    let pal = palette(config.theme_index);
    let mut canvas = render::new_canvas(pal.bg);

    let m1 = Metric::from_u8(config.slot1_metric);
    let m2 = Metric::from_u8(config.slot2_metric);
    let r1 = read_metric(m1, s, config);
    let r2 = read_metric(m2, s, config);

    stroke_arc(&mut canvas, C, C, 186.7, -132.0, 264.0, 26.5, pal.track);
    stroke_gradient_arc(
        &mut canvas,
        C,
        C,
        186.7,
        -132.0,
        264.0 * r1.fraction.max(0.03),
        25.5,
        if r1.hot { HOT } else { pal.a_start },
        if r1.hot { rgb(255, 130, 50) } else { pal.a_end },
    );

    stroke_arc(&mut canvas, C, C, 145.3, -133.0, 266.0, 26.5, pal.track);
    stroke_gradient_arc(
        &mut canvas,
        C,
        C,
        145.3,
        -133.0,
        266.0 * r2.fraction.max(0.03),
        25.5,
        if r2.hot { HOT } else { pal.b_start },
        if r2.hot { rgb(255, 130, 50) } else { pal.b_end },
    );

    // Upper slot (Slot 1 — identical typography size as Slot 2)
    text.draw_centered(
        &mut canvas,
        r1.label,
        C,
        152.0,
        &TextStyle { size: 19.0, weight: Weight::BOLD, color: if r1.hot { HOT } else { pal.a_end }, ..TextStyle::default() },
    );
    text.draw_centered(
        &mut canvas,
        &r1.value,
        C,
        196.0,
        &TextStyle { size: 50.0, weight: Weight::BOLD, color: if r1.hot { HOT } else { WHITE }, ..TextStyle::default() },
    );

    // Lower slot (Slot 2 — identical typography size as Slot 1)
    text.draw_centered(
        &mut canvas,
        r2.label,
        C,
        256.0,
        &TextStyle { size: 19.0, weight: Weight::BOLD, color: if r2.hot { HOT } else { pal.b_start }, ..TextStyle::default() },
    );
    text.draw_centered(
        &mut canvas,
        &r2.value,
        C,
        300.0,
        &TextStyle { size: 50.0, weight: Weight::BOLD, color: if r2.hot { HOT } else { WHITE }, ..TextStyle::default() },
    );

    let bottom = if !config.custom_text.is_empty() {
        config.custom_text.clone()
    } else if config.show_mem && m1 != Metric::MemLoad && m2 != Metric::MemLoad {
        format!("MEM {}% · {:.1}G", s.mem_load, s.mem_used_gb)
    } else if config.show_clock {
        format_time(&local_time())
    } else {
        String::new()
    };
    if !bottom.is_empty() {
        fill_rounded_rect(&mut canvas, C - 98.0, 386.0, 196.0, 34.0, 17.0, pal.card);
        text.draw_centered(
            &mut canvas,
            &bottom,
            C,
            403.0,
            &TextStyle { size: 18.0, weight: Weight::BOLD, color: pal.mem, ..TextStyle::default() },
        );
    }

    canvas
}

/// Preset 5: 官方「液态填充」(动态液面与大字跟随槽1 + 底部独立副指标胶囊)
fn preset_fade_fill(text: &mut TextRenderer, s: &Sample, config: &Config) -> Pixmap {
    let pal = palette(config.theme_index);
    let mut canvas = render::new_canvas(rgb(8, 8, 14));
    let now = local_time();

    let m1 = Metric::from_u8(config.slot1_metric);
    let r1 = read_metric(m1, s, config);

    let level = r1.fraction.clamp(0.18, 0.92);
    let phase = (now.wSecond as f32) * 0.65;

    let top_c = if r1.hot { HOT } else { pal.b_start };
    let bot_c = if r1.hot { rgb(140, 16, 40) } else { pal.a_start };
    draw_fade_fill(&mut canvas, level, phase, top_c, bot_c);

    stroke_arc(&mut canvas, C, C, 232.0, 0.0, 360.0, 6.0, rgba(255, 255, 255, 42));

    if config.show_clock {
        text.draw_centered_shadow(
            &mut canvas,
            &format_time(&now),
            C,
            92.0,
            &TextStyle { size: 30.0, weight: Weight::BOLD, color: SILVER, ..TextStyle::default() },
        );
    }

    text.draw_centered_shadow(
        &mut canvas,
        r1.label,
        C,
        162.0,
        &TextStyle { size: 24.0, weight: Weight::BOLD, color: WHITE, ..TextStyle::default() },
    );
    text.draw_centered_shadow(
        &mut canvas,
        &r1.value,
        C,
        242.0,
        &TextStyle { size: 112.0, weight: Weight::BOLD, color: WHITE, ..TextStyle::default() },
    );

    let row = enabled_aux_parts(s, config, Some(m1));
    if !row.is_empty() {
        fill_rounded_rect(&mut canvas, C - 168.0, 326.0, 336.0, 40.0, 20.0, rgba(8, 8, 16, 145));
        text.draw_centered(
            &mut canvas,
            &row.into_iter().take(3).collect::<Vec<_>>().join("  ·  "),
            C,
            346.0,
            &TextStyle { size: 20.0, weight: Weight::BOLD, color: WHITE, ..TextStyle::default() },
        );
    }

    if !config.custom_text.is_empty() {
        text.draw_centered_shadow(
            &mut canvas,
            &config.custom_text,
            C,
            402.0,
            &TextStyle { size: 22.0, weight: Weight::BOLD, color: WHITE, ..TextStyle::default() },
        );
    }

    canvas
}

/// Renders a transparent 480x480 overlay layer strictly honoring the 5 independent toggles.
pub fn overlay(text: &mut TextRenderer, s: &Sample, config: &Config) -> Pixmap {
    let mut canvas = render::new_transparent_canvas();
    let pal = palette(config.theme_index);
    let ink = overlay_color(config.overlay_color_index, pal);
    let hot = any_temp_hot(s, config);
    let scale = (config.overlay_scale.clamp(70, 140) as f32) / 100.0;
    let now = local_time();

    let cy = match config.overlay_position {
        1 => 136.0,
        2 => 342.0,
        _ => C,
    };

    let draw_pill = |canvas: &mut Pixmap, w: f32, h: f32, center_y: f32| {
        fill_rounded_rect(canvas, C - w / 2.0, center_y - h / 2.0, w, h, h.min(36.0) / 2.0, rgba(10, 10, 16, 140));
    };

    match config.overlay_mode {
        1 => {
            let line1 = build_stats_line_primary(s, config);
            let line2 = build_stats_line_secondary(s, config);
            let has2 = !line2.is_empty();
            draw_pill(&mut canvas, (316.0 * scale).min(416.0), (if has2 { 108.0 } else { 66.0 }) * scale, cy);
            let primary_color = if hot { HOT } else { ink };
            if has2 {
                text.draw_centered_shadow(
                    &mut canvas,
                    &line1,
                    C,
                    cy - 20.0 * scale,
                    &TextStyle { size: 32.0 * scale, weight: Weight::BOLD, color: primary_color, ..TextStyle::default() },
                );
                text.draw_centered_shadow(
                    &mut canvas,
                    &line2,
                    C,
                    cy + 24.0 * scale,
                    &TextStyle { size: 22.0 * scale, weight: Weight::BOLD, color: WHITE, ..TextStyle::default() },
                );
            } else {
                text.draw_centered_shadow(
                    &mut canvas,
                    &line1,
                    C,
                    cy,
                    &TextStyle { size: 32.0 * scale, weight: Weight::BOLD, color: primary_color, ..TextStyle::default() },
                );
            }
        }
        2 => {
            let time = format_time(&now);
            let date = format_date_zh(&now);
            draw_pill(&mut canvas, (286.0 * scale).min(400.0), (124.0 * scale).min(180.0), cy);
            text.draw_centered_shadow(
                &mut canvas,
                &time,
                C,
                cy - 18.0 * scale,
                &TextStyle { size: 78.0 * scale, weight: Weight::BOLD, color: ink, ..TextStyle::default() },
            );
            text.draw_centered_shadow(
                &mut canvas,
                &date,
                C,
                cy + 38.0 * scale,
                &TextStyle { size: 24.0 * scale, weight: Weight::NORMAL, color: WHITE, ..TextStyle::default() },
            );
        }
        3 => {
            let msg = if config.custom_text.is_empty() { "Make It Yours" } else { &config.custom_text };
            draw_pill(&mut canvas, (320.0 * scale).min(410.0), (74.0 * scale).min(120.0), cy);
            text.draw_centered_shadow(
                &mut canvas,
                msg,
                C,
                cy,
                &TextStyle { size: 36.0 * scale, weight: Weight::BOLD, color: ink, ..TextStyle::default() },
            );
        }
        _ => {
            let time = format_time(&now);
            let stats_line = build_compact_stats(s, config);
            let has_custom = !config.custom_text.is_empty();
            let pill_h = (if has_custom { 150.0 } else { 126.0 }) * scale;
            draw_pill(&mut canvas, (342.0 * scale).min(420.0), pill_h.min(200.0), cy);

            let top_y = cy - (if has_custom { 34.0 } else { 22.0 }) * scale;
            text.draw_centered_shadow(
                &mut canvas,
                &time,
                C,
                top_y,
                &TextStyle { size: 64.0 * scale, weight: Weight::BOLD, color: ink, ..TextStyle::default() },
            );
            text.draw_centered_shadow(
                &mut canvas,
                &stats_line,
                C,
                top_y + 52.0 * scale,
                &TextStyle {
                    size: 22.0 * scale,
                    weight: Weight::BOLD,
                    color: if hot { HOT } else { WHITE },
                    ..TextStyle::default()
                },
            );
            if has_custom {
                text.draw_centered_shadow(
                    &mut canvas,
                    &config.custom_text,
                    C,
                    top_y + 84.0 * scale,
                    &TextStyle { size: 20.0 * scale, weight: Weight::NORMAL, color: SILVER, ..TextStyle::default() },
                );
            }
        }
    }

    canvas
}

fn build_compact_stats(s: &Sample, config: &Config) -> String {
    let parts = enabled_aux_parts(s, config, None);
    if parts.is_empty() {
        format!("CPU {:.0}%", s.cpu_load)
    } else {
        parts.into_iter().take(3).collect::<Vec<_>>().join(" · ")
    }
}

fn build_stats_line_primary(s: &Sample, config: &Config) -> String {
    let mut parts = Vec::new();
    if config.show_cpu_temp && let Some(t) = s.cpu_temp {
        parts.push(format!("CPU {t}°C"));
    }
    if config.show_cpu {
        parts.push(format!("CPU {:.0}%", s.cpu_load));
    }
    if config.show_gpu_temp {
        if let Some(t) = s.gpu_temp {
            parts.push(format!("GPU {t}°C"));
        }
    }
    if parts.is_empty() && config.show_gpu_load {
        if let Some(l) = s.gpu_load {
            parts.push(format!("显卡 {l}%"));
        }
    }
    if parts.is_empty() && config.show_mem {
        parts.push(format!("内存 {}%", s.mem_load));
    }
    if parts.is_empty() {
        format!("CPU {:.0}%", s.cpu_load)
    } else {
        parts.into_iter().take(2).collect::<Vec<_>>().join("  ")
    }
}

fn build_stats_line_secondary(s: &Sample, config: &Config) -> String {
    let mut parts = Vec::new();
    if config.show_gpu_load && (config.show_cpu || config.show_gpu_temp) {
        if let Some(l) = s.gpu_load {
            parts.push(format!("显卡 {l}%"));
        }
    }
    if config.show_mem && (config.show_cpu || config.show_gpu_temp || config.show_gpu_load) {
        parts.push(format!("内存 {}% ({:.1}G)", s.mem_load, s.mem_used_gb));
    }
    if !config.custom_text.is_empty() {
        parts.push(config.custom_text.clone());
    }
    parts.join(" · ")
}

fn local_time() -> SYSTEMTIME {
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    t
}
