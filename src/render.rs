//! Offscreen drawing for the 480x480 LCD: tiny-skia for shapes and images,
//! cosmic-text for text (Pretendard + Windows CJK), jpeg-encoder for the wire format.

use std::path::Path;

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, Weight};
use tiny_skia::{
    Color, ColorU8, FillRule, FilterQuality, LineCap, Paint, PathBuilder, Pixmap, PixmapPaint, PremultipliedColorU8,
    Stroke, Transform,
};

pub const SIZE: u32 = 480;
const JPEG_QUALITY: u8 = 85;

pub const fn rgb(r: u8, g: u8, b: u8) -> ColorU8 {
    ColorU8::from_rgba(r, g, b, 255)
}

pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> ColorU8 {
    ColorU8::from_rgba(r, g, b, a)
}

pub fn lerp_color(a: ColorU8, b: ColorU8, t: f32) -> ColorU8 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    ColorU8::from_rgba(mix(a.red(), b.red()), mix(a.green(), b.green()), mix(a.blue(), b.blue()), mix(a.alpha(), b.alpha()))
}

pub fn new_canvas(background: ColorU8) -> Pixmap {
    let mut pixmap = Pixmap::new(SIZE, SIZE).expect("non-zero size");
    let c = background;
    pixmap.fill(Color::from_rgba8(c.red(), c.green(), c.blue(), c.alpha()));
    pixmap
}

/// Transparent 480x480 canvas used to cache overlay widgets between frames.
pub fn new_transparent_canvas() -> Pixmap {
    Pixmap::new(SIZE, SIZE).expect("non-zero size")
}

/// Decodes an embedded PNG byte slice into a Premultiplied RGBA Pixmap (preserving transparency).
pub fn decode_png_pixmap(bytes: &[u8]) -> Pixmap {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .expect("embedded png")
        .into_rgba8();
    let (w, h) = img.dimensions();
    let mut pixmap = Pixmap::new(w, h).expect("non-zero png");
    for (src, dst) in img.pixels().zip(pixmap.pixels_mut()) {
        let [r, g, b, a] = src.0;
        let a32 = a as u32;
        let pr = ((r as u32 * a32 + 127) / 255) as u8;
        let pg = ((g as u32 * a32 + 127) / 255) as u8;
        let pb = ((b as u32 * a32 + 127) / 255) as u8;
        *dst = PremultipliedColorU8::from_rgba(pr, pg, pb, a).expect("premultiplied");
    }
    pixmap
}

/// Encodes the canvas as the baseline JPEG the device expects.
pub fn to_jpeg(pixmap: &Pixmap) -> Vec<u8> {
    let mut out = Vec::new();
    to_jpeg_into(pixmap, &mut out);
    out
}

/// Encodes into a reusable buffer to avoid per-frame allocations during streaming.
pub fn to_jpeg_into(pixmap: &Pixmap, out: &mut Vec<u8>) {
    out.clear();
    jpeg_encoder::Encoder::new(out, JPEG_QUALITY)
        .encode(pixmap.data(), SIZE as u16, SIZE as u16, jpeg_encoder::ColorType::Rgba)
        .expect("in-memory encode");
}

/// Loads any image file, center-crops it to a square and scales it to the LCD size.
pub fn load_image(path: &Path) -> image::ImageResult<Pixmap> {
    Ok(fit_to_canvas(image::open(path)?, image::imageops::FilterType::Lanczos3))
}

/// Center-crops to a square, scales to the LCD size and flattens transparency onto black.
pub fn fit_to_canvas(img: image::DynamicImage, filter: image::imageops::FilterType) -> Pixmap {
    let side = img.width().min(img.height());
    let (x, y) = ((img.width() - side) / 2, (img.height() - side) / 2);
    let img = img.crop_imm(x, y, side, side);
    let img = if side == SIZE { img } else { img.resize_exact(SIZE, SIZE, filter) }.into_rgba8();
    let mut pixmap = new_canvas(rgb(0, 0, 0));
    for (src, dst) in img.pixels().zip(pixmap.pixels_mut()) {
        let [r, g, b, a] = src.0;
        let s = |c: u8| (c as u16 * a as u16 / 255) as u8;
        *dst = PremultipliedColorU8::from_rgba(s(r), s(g), s(b), 255).expect("opaque");
    }
    pixmap
}

/// Darkens an opaque canvas in-place by `dim_percent` (0..=90) using fast integer math.
pub fn dim_pixmap(pixmap: &mut Pixmap, dim_percent: u8) {
    let dim = dim_percent.min(90) as u32;
    if dim == 0 {
        return;
    }
    let keep = (100 - dim) * 256 / 100;
    for p in pixmap.pixels_mut() {
        let r = ((p.red() as u32 * keep) >> 8) as u8;
        let g = ((p.green() as u32 * keep) >> 8) as u8;
        let b = ((p.blue() as u32 * keep) >> 8) as u8;
        *p = PremultipliedColorU8::from_rgba(r, g, b, 255).expect("opaque");
    }
}

/// Composites a transparent overlay canvas onto `base`.
pub fn composite_overlay(base: &mut Pixmap, overlay: &Pixmap) {
    let paint = PixmapPaint::default();
    base.draw_pixmap(0, 0, overlay.as_ref(), &paint, Transform::identity(), None);
}

/// Rotates the canvas clockwise about its center.
/// Uses exact lossless pixel-copy fast paths for 90°/180°/270° (zero blur, ~0.08ms).
pub fn rotate(pixmap: &Pixmap, degrees: f32) -> Pixmap {
    let deg = degrees.rem_euclid(360.0);
    if deg == 0.0 {
        return pixmap.clone();
    }
    let n = SIZE as usize;
    if (deg - 180.0).abs() < 0.01 {
        let mut out = Pixmap::new(SIZE, SIZE).expect("non-zero size");
        let src = pixmap.pixels();
        let dst = out.pixels_mut();
        let len = src.len();
        for i in 0..len {
            dst[len - 1 - i] = src[i];
        }
        return out;
    }
    if (deg - 90.0).abs() < 0.01 {
        let mut out = Pixmap::new(SIZE, SIZE).expect("non-zero size");
        let src = pixmap.pixels();
        let dst = out.pixels_mut();
        for y in 0..n {
            for x in 0..n {
                dst[x * n + (n - 1 - y)] = src[y * n + x];
            }
        }
        return out;
    }
    if (deg - 270.0).abs() < 0.01 {
        let mut out = Pixmap::new(SIZE, SIZE).expect("non-zero size");
        let src = pixmap.pixels();
        let dst = out.pixels_mut();
        for y in 0..n {
            for x in 0..n {
                dst[(n - 1 - x) * n + y] = src[y * n + x];
            }
        }
        return out;
    }
    let corner = pixmap.pixels()[0].demultiply();
    let mut out = new_canvas(corner);
    let center = SIZE as f32 / 2.0;
    let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..PixmapPaint::default() };
    out.draw_pixmap(0, 0, pixmap.as_ref(), &paint, Transform::from_rotate_at(deg, center, center), None);
    out
}

/// Strokes a solid arc around (cx, cy). Angles are degrees clockwise from 12 o'clock.
pub fn stroke_arc(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, start: f32, sweep: f32, width: f32, color: ColorU8) {
    if sweep.abs() < 0.1 {
        return;
    }
    let steps = (sweep.abs() / 2.0).ceil().max(2.0) as usize;
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let a = (start + sweep * i as f32 / steps as f32).to_radians();
        let (x, y) = (cx + r * a.sin(), cy - r * a.cos());
        if i == 0 { pb.move_to(x, y) } else { pb.line_to(x, y) }
    }
    let Some(path) = pb.finish() else { return };
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.red(), color.green(), color.blue(), color.alpha());
    paint.anti_alias = true;
    let stroke = Stroke { width, line_cap: LineCap::Round, ..Stroke::default() };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// Strokes a smooth neon gradient arc around (cx, cy) from `color_a` to `color_b`.
pub fn stroke_gradient_arc(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    start: f32,
    sweep: f32,
    width: f32,
    color_a: ColorU8,
    color_b: ColorU8,
) {
    if sweep.abs() < 0.5 {
        return;
    }
    let segs = (sweep.abs() / 4.0).ceil().clamp(4.0, 90.0) as usize;
    let mut paint = Paint::default();
    paint.anti_alias = true;
    let stroke = Stroke { width, line_cap: LineCap::Round, ..Stroke::default() };
    for i in 0..segs {
        let t0 = i as f32 / segs as f32;
        let t1 = (i + 1) as f32 / segs as f32;
        let a0 = (start + sweep * t0).to_radians();
        let a1 = (start + sweep * t1).to_radians();
        let mut pb = PathBuilder::new();
        pb.move_to(cx + r * a0.sin(), cy - r * a0.cos());
        pb.line_to(cx + r * a1.sin(), cy - r * a1.cos());
        if let Some(path) = pb.finish() {
            let c = lerp_color(color_a, color_b, (t0 + t1) * 0.5);
            paint.set_color_rgba8(c.red(), c.green(), c.blue(), c.alpha());
            pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }
}

/// Draws a sleek horizontal gradient glow divider line centered at `(cx, y)`.
pub fn draw_gradient_divider(pixmap: &mut Pixmap, cx: f32, y: f32, width: f32, height: f32, left: ColorU8, right: ColorU8) {
    let x0 = (cx - width / 2.0).round().max(0.0) as i32;
    let x1 = (cx + width / 2.0).round().min(SIZE as f32) as i32;
    let y0 = (y - height / 2.0).round().max(0.0) as i32;
    let y1 = (y + height / 2.0).round().min(SIZE as f32) as i32;
    let span = (x1 - x0).max(1) as f32;
    for py in y0..y1 {
        for px in x0..x1 {
            let t = (px - x0) as f32 / span;
            // Fade smoothly at the two ends
            let edge = (t * 5.0).min((1.0 - t) * 5.0).clamp(0.0, 1.0);
            let c = lerp_color(left, right, t);
            let a = (c.alpha() as f32 * edge) as u8;
            blend_rgba(pixmap, px, py, c.red(), c.green(), c.blue(), a);
        }
    }
}

/// Renders an official 480x480 alpha mask (like TechSpectrumRing or HexgonalFilled)
/// with angular sweep progress: lit region gets gradient `c_start -> c_end` (or original
/// mask RGB if `use_mask_rgb` is true), unlit region gets `track`.
/// Angles are clockwise from 12 o'clock.
pub fn draw_angular_mask(
    canvas: &mut Pixmap,
    mask: &Pixmap,
    start_deg: f32,
    sweep_deg: f32,
    fraction: f32,
    clockwise: bool,
    c_start: ColorU8,
    c_end: ColorU8,
    track: ColorU8,
    use_mask_rgb: bool,
) {
    let frac = fraction.clamp(0.0, 1.0);
    let active_sweep = sweep_deg * frac;
    let cx = SIZE as f32 / 2.0;
    let cy = SIZE as f32 / 2.0;
    let w = mask.width().min(SIZE);
    let h = mask.height().min(SIZE);
    let mask_pixels = mask.pixels();
    let dst_pixels = canvas.pixels_mut();

    for y in 0..h {
        let dy = y as f32 - cy;
        for x in 0..w {
            let mp = mask_pixels[(y * mask.width() + x) as usize];
            let ma = mp.alpha();
            if ma == 0 {
                continue;
            }
            let dx = x as f32 - cx;
            // Clockwise angle from 12 o'clock in [0, 360)
            let ang = dx.atan2(-dy).to_degrees().rem_euclid(360.0);
            let rel = if clockwise {
                (ang - start_deg).rem_euclid(360.0)
            } else {
                (start_deg - ang).rem_euclid(360.0)
            };
            if rel > sweep_deg {
                continue;
            }
            let (sr, sg, sb) = if rel <= active_sweep && frac > 0.005 {
                if use_mask_rgb {
                    let demul = mp.demultiply();
                    (demul.red(), demul.green(), demul.blue())
                } else {
                    let t = (rel / sweep_deg.max(1.0)).clamp(0.0, 1.0);
                    let c = lerp_color(c_start, c_end, t);
                    (c.red(), c.green(), c.blue())
                }
            } else {
                (track.red(), track.green(), track.blue())
            };
            let idx = (y * SIZE + x) as usize;
            let dst = dst_pixels[idx];
            let a = ma as u32;
            let inv = 255 - a;
            let nr = ((sr as u32 * a + dst.red() as u32 * inv + 127) / 255) as u8;
            let ng = ((sg as u32 * a + dst.green() as u32 * inv + 127) / 255) as u8;
            let nb = ((sb as u32 * a + dst.blue() as u32 * inv + 127) / 255) as u8;
            dst_pixels[idx] = PremultipliedColorU8::from_rgba(nr, ng, nb, 255).expect("opaque");
        }
    }
}

/// Renders the official `Single-Bar-Ring.png` (438x220 bottom semicircle hex-dot bar)
/// sweeping left-to-right according to `fraction`, with unlit dots dimmed as dark track.
pub fn draw_bottom_bar_ring(canvas: &mut Pixmap, bar: &Pixmap, fraction: f32, hot_override: Option<ColorU8>) {
    let frac = fraction.clamp(0.0, 1.0);
    let ox = ((SIZE - bar.width()) / 2) as i32;
    let oy = (SIZE - bar.height() - 16) as i32;
    let bw = bar.width();
    let bh = bar.height();
    let bar_pixels = bar.pixels();
    let cx = bw as f32 / 2.0;

    for y in 0..bh {
        for x in 0..bw {
            let mp = bar_pixels[(y * bw + x) as usize];
            let ma = mp.alpha();
            if ma == 0 {
                continue;
            }
            // Angle along bottom semicircle: left (180 deg) -> bottom (90 deg) -> right (0 deg), normalized 0..1
            let dx = x as f32 - cx;
            let dy = y as f32 + 4.0;
            let ang = dy.atan2(dx).to_degrees().clamp(0.0, 180.0);
            let pos = (180.0 - ang) / 180.0;
            let (sr, sg, sb, sa) = if pos <= frac && frac > 0.005 {
                if let Some(hc) = hot_override {
                    (hc.red(), hc.green(), hc.blue(), ma)
                } else {
                    let d = mp.demultiply();
                    (d.red(), d.green(), d.blue(), ma)
                }
            } else {
                (47, 47, 52, (ma as u32 * 165 / 255) as u8)
            };
            blend_rgba(canvas, ox + x as i32, oy + y as i32, sr, sg, sb, sa);
        }
    }
}

/// Official Cooler Master "Fade Fill" rising neon gradient liquid background inside the circle.
pub fn draw_fade_fill(canvas: &mut Pixmap, level: f32, phase: f32, top_color: ColorU8, bottom_color: ColorU8) {
    let lvl = level.clamp(0.08, 0.96);
    let fill_top = SIZE as f32 * (1.0 - lvl);
    let pixels = canvas.pixels_mut();
    for y in 0..SIZE {
        let yf = y as f32;
        for x in 0..SIZE {
            let xf = x as f32;
            let wave = (xf * 0.026 + phase).sin() * 9.0 + (xf * 0.014 - phase * 0.7).cos() * 5.0;
            let surface = fill_top + wave;
            if yf < surface - 2.0 {
                continue;
            }
            let edge_alpha = ((yf - (surface - 2.0)) / 3.0).clamp(0.0, 1.0);
            let depth = ((yf - surface) / (SIZE as f32 - surface).max(1.0)).clamp(0.0, 1.0);
            let c = lerp_color(top_color, bottom_color, depth);
            // Bright luminous crest right at the liquid surface
            let crest = (1.0 - (depth * 14.0).min(1.0)) * 0.35;
            let sr = (c.red() as f32 + (255.0 - c.red() as f32) * crest) as u8;
            let sg = (c.green() as f32 + (255.0 - c.green() as f32) * crest) as u8;
            let sb = (c.blue() as f32 + (255.0 - c.blue() as f32) * crest) as u8;
            let a = (edge_alpha * 225.0) as u32;
            let inv = 255 - a;
            let idx = (y * SIZE + x) as usize;
            let dst = pixels[idx];
            let nr = ((sr as u32 * a + dst.red() as u32 * inv + 127) / 255) as u8;
            let ng = ((sg as u32 * a + dst.green() as u32 * inv + 127) / 255) as u8;
            let nb = ((sb as u32 * a + dst.blue() as u32 * inv + 127) / 255) as u8;
            pixels[idx] = PremultipliedColorU8::from_rgba(nr, ng, nb, 255).expect("opaque");
        }
    }
}

/// Fills a rounded rectangle at `(x, y)` with size `(w, h)` and corner radius `r`.
pub fn fill_rounded_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, radius: f32, color: ColorU8) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let r = radius.min(w / 2.0).min(h / 2.0).max(0.0);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    if r > 0.0 {
        pb.quad_to(x + w, y, x + w, y + r);
    }
    pb.line_to(x + w, y + h - r);
    if r > 0.0 {
        pb.quad_to(x + w, y + h, x + w - r, y + h);
    }
    pb.line_to(x + r, y + h);
    if r > 0.0 {
        pb.quad_to(x, y + h, x, y + h - r);
    }
    pb.line_to(x, y + r);
    if r > 0.0 {
        pb.quad_to(x, y, x + r, y);
    }
    pb.close();
    let Some(path) = pb.finish() else { return };
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.red(), color.green(), color.blue(), color.alpha());
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

/// Text rendering state. Uses bundled open-source Pretendard (SIL OFL) for digits/Latin
/// and lazily loads one Windows CJK font file for Chinese glyphs.
pub struct TextRenderer {
    fonts: FontSystem,
    cache: SwashCache,
    cjk_family: Option<&'static str>,
}

pub struct TextStyle<'a> {
    pub size: f32,
    pub weight: Weight,
    pub family: Family<'a>,
    pub color: ColorU8,
}

impl Default for TextStyle<'_> {
    fn default() -> Self {
        TextStyle { size: 32.0, weight: Weight::NORMAL, family: Family::Name("Pretendard"), color: rgb(255, 255, 255) }
    }
}

impl TextRenderer {
    pub fn new() -> TextRenderer {
        const FACES: [&[u8]; 2] = [
            include_bytes!("../ui/fonts/Pretendard-Regular.otf"),
            include_bytes!("../ui/fonts/Pretendard-Bold.otf"),
        ];
        let mut db = cosmic_text::fontdb::Database::new();
        for face in FACES {
            db.load_font_source(cosmic_text::fontdb::Source::Binary(std::sync::Arc::new(face)));
        }

        let cjk_candidates = [
            (r"C:\Windows\Fonts\msyh.ttc", "Microsoft YaHei"),
            (r"C:\Windows\Fonts\simhei.ttf", "SimHei"),
            (r"C:\Windows\Fonts\Deng.ttf", "DengXian"),
        ];
        let mut cjk_family = None;
        for (path, family) in cjk_candidates {
            if Path::new(path).exists() && db.load_font_file(path).is_ok() {
                if path.ends_with("msyh.ttc") && Path::new(r"C:\Windows\Fonts\msyhbd.ttc").exists() {
                    let _ = db.load_font_file(r"C:\Windows\Fonts\msyhbd.ttc");
                }
                cjk_family = Some(family);
                break;
            }
        }
        if let Some(fam) = cjk_family {
            db.set_sans_serif_family(fam);
        }

        TextRenderer {
            fonts: FontSystem::new_with_locale_and_db("zh-CN".into(), db),
            cache: SwashCache::new(),
            cjk_family,
        }
    }

    fn effective_family<'a>(&self, text: &str, requested: Family<'a>) -> Family<'a> {
        if has_cjk(text)
            && let Some(fam) = self.cjk_family
        {
            return Family::Name(fam);
        }
        requested
    }

    pub fn draw_centered(&mut self, pixmap: &mut Pixmap, text: &str, cx: f32, cy: f32, style: &TextStyle) {
        if text.is_empty() {
            return;
        }
        let family = self.effective_family(text, style.family);
        let metrics = Metrics::new(style.size, style.size * 1.2);
        let mut buffer = Buffer::new(&mut self.fonts, metrics);
        let attrs = Attrs::new().family(family).weight(style.weight);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        let width = buffer.layout_runs().map(|run| run.line_w).fold(0.0, f32::max);
        let left = (cx - width / 2.0).round() as i32;
        let top = (cy - metrics.line_height / 2.0).round() as i32;

        let c = style.color;
        let color = cosmic_text::Color::rgba(c.red(), c.green(), c.blue(), c.alpha());
        buffer.draw(&mut self.fonts, &mut self.cache, color, |x, y, w, h, glyph| {
            for py in 0..h as i32 {
                for px in 0..w as i32 {
                    blend_glyph(pixmap, left + x + px, top + y + py, glyph);
                }
            }
        });
    }

    pub fn draw_centered_shadow(&mut self, pixmap: &mut Pixmap, text: &str, cx: f32, cy: f32, style: &TextStyle) {
        if text.is_empty() {
            return;
        }
        let shadow = TextStyle {
            size: style.size,
            weight: style.weight,
            family: style.family,
            color: rgba(0, 0, 0, 215),
        };
        let off = (style.size * 0.05).clamp(1.5, 4.0);
        self.draw_centered(pixmap, text, cx + off, cy + off, &shadow);
        self.draw_centered(pixmap, text, cx, cy, style);
    }

    pub fn draw_left(&mut self, pixmap: &mut Pixmap, text: &str, x: f32, cy: f32, style: &TextStyle) {
        if text.is_empty() {
            return;
        }
        let family = self.effective_family(text, style.family);
        let metrics = Metrics::new(style.size, style.size * 1.2);
        let mut buffer = Buffer::new(&mut self.fonts, metrics);
        let attrs = Attrs::new().family(family).weight(style.weight);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        let left = x.round() as i32;
        let top = (cy - metrics.line_height / 2.0).round() as i32;

        let c = style.color;
        let color = cosmic_text::Color::rgba(c.red(), c.green(), c.blue(), c.alpha());
        buffer.draw(&mut self.fonts, &mut self.cache, color, |gx, gy, w, h, glyph| {
            for py in 0..h as i32 {
                for px in 0..w as i32 {
                    blend_glyph(pixmap, left + gx + px, top + gy + py, glyph);
                }
            }
        });
    }

    pub fn draw_right(&mut self, pixmap: &mut Pixmap, text: &str, right_x: f32, cy: f32, style: &TextStyle) {
        if text.is_empty() {
            return;
        }
        let family = self.effective_family(text, style.family);
        let metrics = Metrics::new(style.size, style.size * 1.2);
        let mut buffer = Buffer::new(&mut self.fonts, metrics);
        let attrs = Attrs::new().family(family).weight(style.weight);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        let width = buffer.layout_runs().map(|run| run.line_w).fold(0.0, f32::max);
        let left = (right_x - width).round() as i32;
        let top = (cy - metrics.line_height / 2.0).round() as i32;

        let c = style.color;
        let color = cosmic_text::Color::rgba(c.red(), c.green(), c.blue(), c.alpha());
        buffer.draw(&mut self.fonts, &mut self.cache, color, |gx, gy, w, h, glyph| {
            for py in 0..h as i32 {
                for px in 0..w as i32 {
                    blend_glyph(pixmap, left + gx + px, top + gy + py, glyph);
                }
            }
        });
    }
}

fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| c >= '\u{2E80}')
}

fn blend_rgba(pixmap: &mut Pixmap, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
    if x < 0 || y < 0 || x >= SIZE as i32 || y >= SIZE as i32 || a == 0 {
        return;
    }
    let i = (y as u32 * SIZE + x as u32) as usize;
    let dst = pixmap.pixels()[i];
    let sa = a as u32;
    let inv = 255 - sa;
    let sr_p = (r as u32 * sa + 127) / 255;
    let sg_p = (g as u32 * sa + 127) / 255;
    let sb_p = (b as u32 * sa + 127) / 255;
    let out_a = (sa + (dst.alpha() as u32 * inv + 127) / 255).min(255) as u8;
    let out_r = (sr_p + (dst.red() as u32 * inv + 127) / 255).min(out_a as u32) as u8;
    let out_g = (sg_p + (dst.green() as u32 * inv + 127) / 255).min(out_a as u32) as u8;
    let out_b = (sb_p + (dst.blue() as u32 * inv + 127) / 255).min(out_a as u32) as u8;
    pixmap.pixels_mut()[i] = PremultipliedColorU8::from_rgba(out_r, out_g, out_b, out_a).expect("premultiplied");
}

fn blend_glyph(pixmap: &mut Pixmap, x: i32, y: i32, color: cosmic_text::Color) {
    blend_rgba(pixmap, x, y, color.r(), color.g(), color.b(), color.a());
}
