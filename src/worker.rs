//! Background thread that owns the device: renders the selected screen,
//! composites optional live overlays, manages multi-screen carousel rotation,
//! streams frames, keeps realtime mode alive and reconnects when the cooler
//! disappears (USB reset, sleep/resume).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;

use crate::config::Config;
use crate::device::{Atmos, KEEPALIVE_INTERVAL};
use crate::gallery::{self, FrameFile};
use crate::pixel;
use crate::pixel_art::{self, PixelFrame, PixelProject};
use crate::render::{self, TextRenderer};
use crate::scenes;
use crate::stats::{Sample, Stats};

/// How often a still frame is resent; also restores the picture after the LCD resets.
const RESEND_INTERVAL: Duration = Duration::from_millis(500);
const LIVE_REDRAW: Duration = Duration::from_secs(1);
const RECONNECT_INTERVAL: Duration = Duration::from_secs(3);
/// Animated previews are thinned to this; the window is small and the cooler gets every frame.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(33);
/// Cap composited animation+overlay encoding to 20 fps so CPU stays very low while keeping 1.0x playback speed.
const OVERLAY_ANIM_MIN_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connected,
    Loading,
    NotFound,
    Error(String),
}

/// Draws generated screens and overlays; keeps fonts and CPU/GPU/RAM counters between frames.
pub struct Renderer {
    text: TextRenderer,
    stats: Stats,
    last_sample: Sample,
}

impl Renderer {
    pub fn new() -> Renderer {
        let mut stats = Stats::new();
        let last_sample = stats.sample();
        Renderer { text: TextRenderer::new(), stats, last_sample }
    }

    pub fn sample(&mut self) -> Sample {
        self.last_sample = self.stats.sample();
        self.last_sample
    }

    /// Draws the clock, pixel or system screen, unrotated.
    pub fn draw(&mut self, config: &Config) -> Pixmap {
        let sample = self.sample();
        match config.screen.as_str() {
            "clock" => scenes::clock(&mut self.text, config),
            "pixel" => pixel::draw(&mut self.text, &sample, config),
            _ => scenes::system(&mut self.text, &sample, config),
        }
    }

    pub fn draw_clock(&mut self, config: &Config) -> Pixmap {
        scenes::clock(&mut self.text, config)
    }

    pub fn draw_pixel(&mut self, config: &Config) -> Pixmap {
        let sample = self.sample();
        pixel::draw(&mut self.text, &sample, config)
    }

    pub fn draw_custom_pixel(&mut self, config: &Config, size: u8, frame: &PixelFrame) -> Pixmap {
        let sample = self.sample();
        pixel::draw_custom_frame(&sample, config, size, frame)
    }

    pub fn draw_custom_pixel_with_guides(
        &mut self,
        config: &Config,
        size: u8,
        frame: &PixelFrame,
        guide_x: Option<i16>,
        guide_y: Option<i16>,
    ) -> Pixmap {
        let sample = self.sample();
        pixel::draw_custom_frame_with_guides(&sample, config, size, frame, guide_x, guide_y)
    }

    pub fn draw_system(&mut self, config: &Config) -> Pixmap {
        let sample = self.sample();
        scenes::system(&mut self.text, &sample, config)
    }

    pub fn draw_overlay(&mut self, config: &Config) -> Pixmap {
        let sample = self.sample();
        scenes::overlay(&mut self.text, &sample, config)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum ActiveTarget {
    System,
    Pixel,
    Clock,
    Gallery(String),
}

fn build_carousel_playlist(config: &Config) -> Vec<ActiveTarget> {
    let mut list = Vec::new();
    if config.carousel_include_system {
        list.push(ActiveTarget::System);
    }
    if config.carousel_include_pixel {
        list.push(ActiveTarget::Pixel);
    }
    if config.carousel_include_clock {
        list.push(ActiveTarget::Clock);
    }
    if config.carousel_include_gallery {
        for item in gallery::list() {
            list.push(ActiveTarget::Gallery(item.id));
        }
    }
    list
}

fn resolve_target(config: &Config, playlist: &[ActiveTarget], carousel_idx: usize) -> Option<ActiveTarget> {
    if config.offline {
        return config.item.clone().map(ActiveTarget::Gallery);
    }
    if config.carousel_enabled && !playlist.is_empty() {
        return Some(playlist[carousel_idx % playlist.len()].clone());
    }
    match config.screen.as_str() {
        "pixel" => Some(ActiveTarget::Pixel),
        "clock" => Some(ActiveTarget::Clock),
        "gallery" => config.item.clone().map(ActiveTarget::Gallery),
        _ => Some(ActiveTarget::System),
    }
}

/// The frames currently being streamed.
enum Playing {
    Nothing,
    Still(Vec<u8>),
    /// A gallery animation, read from disk one frame at a time (zero-reencode path when overlay is off).
    Frames { file: Arc<FrameFile>, index: usize, buf: Vec<u8> },
}

impl Playing {
    fn current(&mut self) -> std::io::Result<Option<&[u8]>> {
        match self {
            Playing::Nothing => Ok(None),
            Playing::Still(f) => Ok(Some(f)),
            Playing::Frames { file, index, buf } => {
                file.read_into(*index, buf)?;
                Ok(Some(buf))
            }
        }
    }

    /// When the current frame should be sent again or replaced.
    fn interval(&self, min_anim: Duration) -> Duration {
        match self {
            Playing::Frames { file, index, .. } => file.delay(*index).max(min_anim),
            _ => RESEND_INTERVAL,
        }
    }

    fn advance(&mut self, min_anim: Duration) {
        if let Playing::Frames { file, index, .. } = self {
            if min_anim.is_zero() {
                *index = (*index + 1) % file.len();
                return;
            }
            let mut elapsed = file.delay(*index).max(Duration::from_millis(1));
            *index = (*index + 1) % file.len();
            let mut steps = 1;
            while elapsed < min_anim && steps < file.len() {
                elapsed += file.delay(*index).max(Duration::from_millis(1));
                *index = (*index + 1) % file.len();
                steps += 1;
            }
        }
    }

    fn is_file(&self, other: &Arc<FrameFile>) -> bool {
        matches!(self, Playing::Frames { file, .. } if Arc::ptr_eq(file, other))
    }
}

/// A gallery item as streamed: its id and the software rotation baked into the frames.
type ItemKey = (String, u16);

enum Msg {
    Config(Config),
    ConfigWithPixel(Config, PixelProject),
    Preview(Config),
    PreviewPixel(Config, u8, PixelFrame, Option<i16>, Option<i16>),
    Loaded(ItemKey, Result<FrameFile, String>),
    Storage(StorageOp),
    Reconnect,
    Quit,
}

/// Changes to the device's stored media (played when no host streams).
pub enum StorageOp {
    /// Replace slot `n` with a JPEG or MP4 file.
    Store(usize, PathBuf),
    Clear(usize),
    /// Re-read which slots are filled.
    Query,
}

pub enum StorageEvent {
    /// Which slots hold a file.
    Slots(Vec<bool>),
    /// Share of an upload into the slot that has been sent.
    Uploading(usize, f32),
    Stored(usize),
    Failed(usize, String),
}

/// Runs one storage operation; returns the slot it touched.
fn run_storage(d: &mut Atmos, op: &StorageOp, report: &dyn Fn(StorageEvent)) -> std::io::Result<Option<usize>> {
    let clear = |d: &mut Atmos, slot: usize| -> std::io::Result<()> {
        // A slot holds either kind; remove both like MasterCTRL does.
        for ext in ["mp4", "jpg"] {
            d.delete_media(&format!("suspend_{slot}.{ext}"), "suspend")?;
            std::thread::sleep(Duration::from_millis(60));
        }
        Ok(())
    };
    match op {
        StorageOp::Store(slot, file) => {
            let data = std::fs::read(file)?;
            let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("jpg").to_ascii_lowercase();
            clear(d, *slot)?;
            let mut last = -1.0f32;
            d.upload(&format!("suspend_{slot}.{ext}"), "suspend", &data, &mut |p| {
                // Whole percents are enough for the UI.
                if p - last >= 0.01 || p >= 1.0 {
                    last = p;
                    report(StorageEvent::Uploading(*slot, p));
                }
            })?;
            Ok(Some(*slot))
        }
        StorageOp::Clear(slot) => clear(d, *slot).map(|_| Some(*slot)),
        StorageOp::Query => Ok(None),
    }
}

/// Pre-encodes a multi-frame custom pixel project into a single reusable `FrameFile` (`active_pixel.bin`)
/// so USB streaming runs with zero per-frame re-rendering or JPEG re-encoding.
fn build_pixel_cache(
    project: &PixelProject,
    config: &Config,
    extra_rot: f32,
) -> std::io::Result<(Arc<FrameFile>, Pixmap)> {
    let (_, _, primary, accent) = pixel::palette_colors(config.pixel_color_index);
    let (bg, grid_dim) = pixel::custom_bg_and_grid(config);
    let shape = pixel::DotShape::from_u8(config.pixel_dot_shape);
    let mut frames = Vec::with_capacity(project.frames.len());
    let mut poster = None;
    for fr in &project.frames {
        let canvas = pixel_art::render_frame_480(
            project.size,
            fr,
            shape,
            config.pixel_show_grid,
            config.pixel_art_color_mode,
            bg,
            grid_dim,
            primary,
            accent,
        );
        if poster.is_none() {
            poster = Some(canvas.clone());
        }
        let wire = render::to_jpeg(&render::rotate(&canvas, extra_rot));
        let delay = pixel_art::scaled_delay(fr.delay_ms, config.pixel_art_speed);
        frames.push((wire, delay));
    }
    let cache_path = PixelProject::active_cache_path();
    if let Some(dir) = cache_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = cache_path.with_extension("tmp");
    FrameFile::write(&tmp, &frames)?;
    let _ = std::fs::remove_file(&cache_path);
    std::fs::rename(&tmp, &cache_path)?;
    let file = Arc::new(FrameFile::open(&cache_path)?);
    let poster = poster.unwrap_or_else(|| render::new_canvas(bg));
    Ok((file, poster))
}

/// First frame of the unrotated item, for the preview or still-image overlay cache.
fn item_poster(id: &str) -> Option<Pixmap> {
    let jpeg = FrameFile::open(&gallery::frames_path(id, 0)).and_then(|f| f.read(0)).ok()?;
    gallery::decode_frame(&jpeg).ok()
}

/// Renders an unrotated preview snapshot for `cfg` without affecting the device stream.
fn render_preview_snapshot(
    renderer: &mut Renderer,
    cfg: &Config,
    custom_preview: Option<&(u8, PixelFrame, Option<i16>, Option<i16>)>,
) -> Option<Pixmap> {
    if cfg.offline || cfg.screen == "gallery" {
        let id = cfg.item.as_deref()?;
        let mut canvas = item_poster(id)?;
        if cfg.overlay_enabled && !cfg.offline {
            let ov = renderer.draw_overlay(cfg);
            render::dim_pixmap(&mut canvas, cfg.overlay_dim);
            render::composite_overlay(&mut canvas, &ov);
        }
        return Some(canvas);
    }
    match cfg.screen.as_str() {
        "pixel" if cfg.pixel_style == 4 => {
            if let Some((sz, fr, gx, gy)) = custom_preview {
                Some(renderer.draw_custom_pixel_with_guides(cfg, *sz, fr, *gx, *gy))
            } else {
                Some(renderer.draw_pixel(cfg))
            }
        }
        "pixel" => Some(renderer.draw_pixel(cfg)),
        "clock" => Some(renderer.draw_clock(cfg)),
        _ => Some(renderer.draw_system(cfg)),
    }
}

/// Opens the item's frames for `key`, generating the rotated copy first if needed (slow).
fn open_item(key: &ItemKey) -> Result<FrameFile, String> {
    let (id, rotation) = key;
    let path = gallery::frames_path(id, *rotation);
    if !path.exists() && *rotation != 0 {
        gallery::make_rotated(id, *rotation)?;
    }
    FrameFile::open(&path).map_err(|e| format!("无法打开图库项目: {e}"))
}

pub struct Worker {
    tx: Sender<Msg>,
    thread: Option<JoinHandle<()>>,
}

/// Callbacks run on the worker thread.
pub struct Hooks {
    /// Each newly shown still (unrotated) and, while `preview` is set, animation frames.
    pub frame: Box<dyn Fn(&Pixmap) + Send>,
    /// Whether the window is open to show animation frames; they are skipped otherwise.
    pub preview: Arc<AtomicBool>,
    pub status: Box<dyn Fn(Status) + Send>,
    pub storage: Box<dyn Fn(StorageEvent) + Send>,
}

impl Worker {
    pub fn spawn(config: Config, hooks: Hooks) -> Worker {
        let (tx, rx) = mpsc::channel::<Msg>();
        let loader_tx = tx.clone();
        let thread = thread::spawn(move || {
            let mut config = config;
            let mut preview_cfg = config.clone();
            let mut pixel_project = PixelProject::load_or_default();
            let mut pixel_cache_dirty = true;
            let mut pixel_anim_idx: usize = 0;
            let mut preview_pixel_frame: Option<(u8, PixelFrame, Option<i16>, Option<i16>)> = None;
            let mut renderer = Renderer::new();
            let mut dev: Option<Atmos> = None;
            let mut status = None;
            let mut set_status = |s: Status| {
                if status.as_ref() != Some(&s) {
                    (hooks.status)(s.clone());
                    status = Some(s);
                }
            };
            let now = Instant::now();
            let (mut next_connect, mut next_keepalive, mut next_draw, mut next_send) = (now, now, now, now);
            let mut next_draft_preview = now + LIVE_REDRAW;
            let mut next_carousel = now + Duration::from_secs(config.carousel_interval_secs.max(5) as u64);
            let mut carousel_idx: usize = 0;
            let mut playlist = build_carousel_playlist(&config);

            let mut playing = Playing::Nothing;
            let mut item: Option<(ItemKey, Arc<FrameFile>)> = None;
            let mut loading: Option<ItemKey> = None;
            // Frames of the playing animation for the UI preview, plus optional inverse rotation to keep preview upright.
            let mut preview_file: Option<(Arc<FrameFile>, f32)> = None;
            let mut next_preview = now;
            // Cached unrotated still background for 1-fps overlay compositing without re-decoding JPEG.
            let mut still_bg: Option<(String, Pixmap)> = None;
            // Cached 480x480 transparent overlay updated once per second.
            let mut overlay_cache: Option<Pixmap> = None;
            // Reusable JPEG output buffer for animated overlay compositing (zero per-frame allocs).
            let mut wire_buf: Vec<u8> = Vec::with_capacity(64 * 1024);

            // Problem with what is shown, reported instead of a plain "connected".
            let mut content_error: Option<String> = None;
            // Settings that must be pushed to the device (on change or reconnect).
            let mut dirty = true;
            let mut storage_ops = std::collections::VecDeque::from([StorageOp::Query]);

            loop {
                let mut wake = next_draw.min(next_send);
                wake = if dev.is_some() { wake.min(next_keepalive) } else { wake.min(next_connect) };
                if config.carousel_enabled && !config.offline {
                    wake = wake.min(next_carousel);
                }
                if preview_cfg != config {
                    wake = wake.min(next_draft_preview);
                }
                match rx.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                    Ok(Msg::Config(new)) => {
                        let hw_changed = new.brightness != config.brightness
                            || new.split_rotation().0 != config.split_rotation().0
                            || new.display_in_sleep != config.display_in_sleep
                            || new.offline != config.offline;
                        if new.offline != config.offline {
                            next_keepalive = Instant::now();
                            next_send = Instant::now();
                        }
                        if new.carousel_enabled != config.carousel_enabled
                            || new.carousel_interval_secs != config.carousel_interval_secs
                            || new.carousel_include_system != config.carousel_include_system
                            || new.carousel_include_pixel != config.carousel_include_pixel
                            || new.carousel_include_clock != config.carousel_include_clock
                            || new.carousel_include_gallery != config.carousel_include_gallery
                        {
                            playlist = build_carousel_playlist(&new);
                            carousel_idx = 0;
                            next_carousel = Instant::now() + Duration::from_secs(new.carousel_interval_secs.max(5) as u64);
                        }
                        if new.pixel_style == 4 {
                            pixel_project = PixelProject::load_or_default();
                            pixel_cache_dirty = true;
                            pixel_anim_idx = 0;
                        }
                        config = new.clone();
                        preview_cfg = new;
                        preview_pixel_frame = None;
                        if hw_changed {
                            dirty = true;
                        }
                        overlay_cache = None;
                        next_draw = Instant::now();
                    }
                    Ok(Msg::ConfigWithPixel(new, proj)) => {
                        let hw_changed = new.brightness != config.brightness
                            || new.split_rotation().0 != config.split_rotation().0
                            || new.display_in_sleep != config.display_in_sleep
                            || new.offline != config.offline;
                        if new.offline != config.offline {
                            next_keepalive = Instant::now();
                            next_send = Instant::now();
                        }
                        if new.carousel_enabled != config.carousel_enabled
                            || new.carousel_interval_secs != config.carousel_interval_secs
                            || new.carousel_include_system != config.carousel_include_system
                            || new.carousel_include_pixel != config.carousel_include_pixel
                            || new.carousel_include_clock != config.carousel_include_clock
                            || new.carousel_include_gallery != config.carousel_include_gallery
                        {
                            playlist = build_carousel_playlist(&new);
                            carousel_idx = 0;
                            next_carousel = Instant::now() + Duration::from_secs(new.carousel_interval_secs.max(5) as u64);
                        }
                        pixel_project = proj;
                        pixel_cache_dirty = true;
                        pixel_anim_idx = 0;
                        config = new.clone();
                        preview_cfg = new;
                        preview_pixel_frame = None;
                        if hw_changed {
                            dirty = true;
                        }
                        overlay_cache = None;
                        next_draw = Instant::now();
                    }
                    Ok(Msg::Preview(draft)) => {
                        preview_cfg = draft;
                        if preview_cfg.screen != "pixel" || preview_cfg.pixel_style != 4 {
                            preview_pixel_frame = None;
                        }
                        if let Some(canvas) =
                            render_preview_snapshot(&mut renderer, &preview_cfg, preview_pixel_frame.as_ref())
                        {
                            (hooks.frame)(&canvas);
                        }
                        next_draft_preview = Instant::now() + LIVE_REDRAW;
                    }
                    Ok(Msg::PreviewPixel(draft, size, frame, gx, gy)) => {
                        preview_cfg = draft;
                        preview_pixel_frame = Some((size, frame, gx, gy));
                        if let Some(canvas) =
                            render_preview_snapshot(&mut renderer, &preview_cfg, preview_pixel_frame.as_ref())
                        {
                            (hooks.frame)(&canvas);
                        }
                        next_draft_preview = Instant::now() + LIVE_REDRAW;
                    }
                    Ok(Msg::Loaded(key, result)) => {
                        if loading.as_ref() == Some(&key) {
                            loading = None;
                            match result {
                                Ok(f) => item = Some((key, Arc::new(f))),
                                Err(e) => content_error = Some(e),
                            }
                            next_draw = Instant::now();
                        }
                    }
                    Ok(Msg::Storage(op)) => {
                        storage_ops.push_back(op);
                        next_send = Instant::now();
                    }
                    Ok(Msg::Reconnect) => {
                        dev = None;
                        next_connect = Instant::now();
                        set_status(Status::NotFound);
                    }
                    Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let now = Instant::now();
                let has_draft = preview_cfg != config || preview_pixel_frame.is_some();

                // Keep live preview fresh when editing an unapplied draft.
                if has_draft && now >= next_draft_preview {
                    next_draft_preview = now + LIVE_REDRAW;
                    if hooks.preview.load(Ordering::Relaxed)
                        && let Some(canvas) =
                            render_preview_snapshot(&mut renderer, &preview_cfg, preview_pixel_frame.as_ref())
                    {
                        (hooks.frame)(&canvas);
                    }
                }

                // Advance carousel playlist if due.
                if config.carousel_enabled && !config.offline && now >= next_carousel {
                    playlist = build_carousel_playlist(&config);
                    if !playlist.is_empty() {
                        carousel_idx = (carousel_idx + 1) % playlist.len();
                    }
                    next_carousel = now + Duration::from_secs(config.carousel_interval_secs.max(5) as u64);
                    next_draw = now;
                }

                let target = resolve_target(&config, &playlist, carousel_idx);
                let overlay_active = config.overlay_enabled && !config.offline && matches!(target, Some(ActiveTarget::Gallery(_)));
                let extra_rot = config.split_rotation().1;

                if now >= next_draw {
                    // Files without overlay don't change by themselves; wait for next config/load/carousel.
                    next_draw = now + Duration::from_secs(3600);
                    match &target {
                        Some(ActiveTarget::Clock) => {
                            let canvas = renderer.draw_clock(&config);
                            if !has_draft {
                                (hooks.frame)(&canvas);
                            }
                            playing = Playing::Still(render::to_jpeg(&render::rotate(&canvas, extra_rot)));
                            item = None;
                            preview_file = None;
                            still_bg = None;
                            content_error = None;
                            next_draw = now + LIVE_REDRAW;
                            next_send = now;
                        }
                        Some(ActiveTarget::Pixel) if config.pixel_style == 4 => {
                            item = None;
                            still_bg = None;
                            content_error = None;
                            let count = pixel_project.frames.len();
                            let has_live_overlay = config.pixel_art_hud != 0
                                || config.pixel_art_show_cpu
                                || config.pixel_art_show_gpu;
                            if count > 1 && !has_live_overlay {
                                // Fast path: pre-encode all pixel frames once into `active_pixel.bin` for zero-reencode USB streaming!
                                if pixel_cache_dirty || !matches!(playing, Playing::Frames { .. }) {
                                    // Drop old FrameFile handle before replacing active_pixel.bin on Windows
                                    playing = Playing::Nothing;
                                    preview_file = None;
                                    match build_pixel_cache(&pixel_project, &config, extra_rot) {
                                        Ok((file, poster)) => {
                                            if !has_draft {
                                                (hooks.frame)(&poster);
                                            }
                                            let unrot = (360.0 - extra_rot).rem_euclid(360.0);
                                            preview_file = Some((file.clone(), unrot));
                                            playing = Playing::Frames { file, index: 0, buf: Vec::new() };
                                            pixel_cache_dirty = false;
                                            next_send = now;
                                        }
                                        Err(e) => {
                                            content_error = Some(format!("像素动画缓存失败: {e}"));
                                        }
                                    }
                                }
                            } else if count > 1 {
                                // Animated pixel art with live HUD overlay (uses <0.15ms LUT renderer)
                                let idx = pixel_anim_idx % count;
                                let fr = &pixel_project.frames[idx];
                                let canvas = renderer.draw_custom_pixel(&config, pixel_project.size, fr);
                                if !has_draft && now >= next_preview && hooks.preview.load(Ordering::Relaxed) {
                                    (hooks.frame)(&canvas);
                                    next_preview = now + PREVIEW_INTERVAL;
                                }
                                let delay = pixel_art::scaled_delay(fr.delay_ms, config.pixel_art_speed);
                                playing = Playing::Still(render::to_jpeg(&render::rotate(&canvas, extra_rot)));
                                preview_file = None;
                                pixel_anim_idx = (idx + 1) % count;
                                next_draw = now + delay;
                                next_send = now;
                            } else {
                                // Single-frame custom pixel art
                                let fr = pixel_project
                                    .frames
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| PixelFrame::blank(pixel_project.size, 120));
                                let canvas = renderer.draw_custom_pixel(&config, pixel_project.size, &fr);
                                if !has_draft {
                                    (hooks.frame)(&canvas);
                                }
                                playing = Playing::Still(render::to_jpeg(&render::rotate(&canvas, extra_rot)));
                                preview_file = None;
                                if has_live_overlay {
                                    next_draw = now + LIVE_REDRAW;
                                }
                                next_send = now;
                            }
                        }
                        Some(ActiveTarget::Pixel) => {
                            let canvas = renderer.draw_pixel(&config);
                            if !has_draft {
                                (hooks.frame)(&canvas);
                            }
                            playing = Playing::Still(render::to_jpeg(&render::rotate(&canvas, extra_rot)));
                            item = None;
                            preview_file = None;
                            still_bg = None;
                            content_error = None;
                            next_draw = now + LIVE_REDRAW;
                            next_send = now;
                        }
                        Some(ActiveTarget::System) => {
                            let canvas = renderer.draw_system(&config);
                            if !has_draft {
                                (hooks.frame)(&canvas);
                            }
                            playing = Playing::Still(render::to_jpeg(&render::rotate(&canvas, extra_rot)));
                            item = None;
                            preview_file = None;
                            still_bg = None;
                            content_error = None;
                            next_draw = now + LIVE_REDRAW;
                            next_send = now;
                        }
                        Some(ActiveTarget::Gallery(id)) => {
                            // When overlay is active, always read unrotated frames (rot=0), composite upright overlay,
                            // and apply extra_rot afterwards so text stays upright at any mounting angle.
                            let file_rot = if overlay_active { 0 } else { extra_rot as u16 };
                            let key = (id.clone(), file_rot);
                            match &item {
                                Some((k, file)) if *k == key => {
                                    content_error = None;
                                    if overlay_active {
                                        let ov = renderer.draw_overlay(&config);
                                        if file.len() == 1 {
                                            // Still image + overlay: decode background once, composite at 1 fps.
                                            let bg = match &still_bg {
                                                Some((bg_id, pix)) if bg_id == id => Some(pix.clone()),
                                                _ => {
                                                    let decoded = file
                                                        .read(0)
                                                        .ok()
                                                        .and_then(|j| gallery::decode_frame(&j).ok());
                                                    if let Some(ref p) = decoded {
                                                        still_bg = Some((id.clone(), p.clone()));
                                                    }
                                                    decoded
                                                }
                                            };
                                            if let Some(mut canvas) = bg {
                                                render::dim_pixmap(&mut canvas, config.overlay_dim);
                                                render::composite_overlay(&mut canvas, &ov);
                                                if !has_draft {
                                                    (hooks.frame)(&canvas);
                                                }
                                                playing = Playing::Still(render::to_jpeg(&render::rotate(&canvas, extra_rot)));
                                            }
                                            preview_file = None;
                                        } else {
                                            // Animated media + overlay: update 1-second cached overlay; keep video streaming smoothly.
                                            overlay_cache = Some(ov);
                                            if !playing.is_file(file) {
                                                preview_file = None;
                                                playing = Playing::Frames { file: file.clone(), index: 0, buf: Vec::new() };
                                                next_send = now;
                                            }
                                        }
                                        next_draw = now + LIVE_REDRAW;
                                        if file.len() == 1 {
                                            next_send = now;
                                        }
                                    } else {
                                        // Zero-reencode fast path (original atmos-lcd behavior).
                                        overlay_cache = None;
                                        if !playing.is_file(file) {
                                            if !has_draft && let Some(poster) = item_poster(id) {
                                                (hooks.frame)(&poster);
                                            }
                                            preview_file = None;
                                            playing = if file.len() == 1 {
                                                match file.read(0) {
                                                    Ok(jpeg) => Playing::Still(jpeg),
                                                    Err(e) => {
                                                        content_error = Some(e.to_string());
                                                        Playing::Nothing
                                                    }
                                                }
                                            } else {
                                                preview_file = if key.1 == 0 {
                                                    Some((file.clone(), 0.0))
                                                } else {
                                                    FrameFile::open(&gallery::frames_path(id, 0))
                                                        .ok()
                                                        .map(|f| (Arc::new(f), 0.0))
                                                };
                                                Playing::Frames { file: file.clone(), index: 0, buf: Vec::new() }
                                            };
                                        }
                                        next_send = now;
                                    }
                                }
                                _ if loading.as_ref() != Some(&key) => {
                                    loading = Some(key.clone());
                                    content_error = None;
                                    let tx = loader_tx.clone();
                                    thread::spawn(move || {
                                        let result = open_item(&key);
                                        let _ = tx.send(Msg::Loaded(key, result));
                                    });
                                }
                                _ => {}
                            }
                        }
                        None => {
                            content_error = None;
                            playing = Playing::Nothing;
                            item = None;
                            preview_file = None;
                            still_bg = None;
                        }
                    }
                }

                if dev.is_none() && now >= next_connect {
                    match Atmos::open() {
                        Ok(d) => {
                            dev = Some(d);
                            dirty = true;
                            next_keepalive = Instant::now();
                            storage_ops.push_back(StorageOp::Query);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => set_status(Status::NotFound),
                        Err(e) => set_status(Status::Error(format!("冷头唤醒重试中: {e}"))),
                    }
                    next_connect = Instant::now() + RECONNECT_INTERVAL;
                }

                let anim_min = if overlay_active { OVERLAY_ANIM_MIN_INTERVAL } else { Duration::ZERO };
                let send_due = now >= next_send;
                let mut composited_ready = false;

                if send_due {
                    next_send = now + playing.interval(anim_min);
                    if overlay_active && matches!(playing, Playing::Frames { .. }) {
                        // Decode current animation frame, composite cached 1-second overlay, update preview & wire_buf.
                        if let Ok(Some(raw_jpeg)) = playing.current()
                            && let Ok(mut canvas) = gallery::decode_frame(raw_jpeg)
                        {
                            render::dim_pixmap(&mut canvas, config.overlay_dim);
                            if let Some(ref ov) = overlay_cache {
                                render::composite_overlay(&mut canvas, ov);
                            }
                            if !has_draft && now >= next_preview && hooks.preview.load(Ordering::Relaxed) {
                                (hooks.frame)(&canvas);
                                next_preview = now + PREVIEW_INTERVAL;
                            }
                            if dev.is_some() {
                                if extra_rot != 0.0 {
                                    let rotated = render::rotate(&canvas, extra_rot);
                                    render::to_jpeg_into(&rotated, &mut wire_buf);
                                } else {
                                    render::to_jpeg_into(&canvas, &mut wire_buf);
                                }
                                composited_ready = true;
                            }
                        }
                    } else if !has_draft
                        && let (Playing::Frames { index, .. }, Some((file, unrot))) = (&playing, &preview_file)
                        && now >= next_preview
                        && hooks.preview.load(Ordering::Relaxed)
                        && let Ok(frame) = file
                            .read(*index)
                            .map_err(|e| e.to_string())
                            .and_then(|j| gallery::decode_frame(&j).map_err(|e| e.to_string()))
                    {
                        if *unrot != 0.0 {
                            let upright = render::rotate(&frame, *unrot);
                            (hooks.frame)(&upright);
                        } else {
                            (hooks.frame)(&frame);
                        }
                        next_preview = now + PREVIEW_INTERVAL;
                    }
                }

                let Some(d) = dev.as_mut() else {
                    if send_due {
                        playing.advance(anim_min);
                    }
                    continue;
                };

                let result = (|| -> std::io::Result<()> {
                    if !storage_ops.is_empty() {
                        while let Some(op) = storage_ops.pop_front() {
                            match run_storage(d, &op, &*hooks.storage) {
                                Ok(Some(slot)) if matches!(op, StorageOp::Store(..)) => {
                                    (hooks.storage)(StorageEvent::Stored(slot))
                                }
                                Ok(_) => {}
                                Err(e) if e.kind() == std::io::ErrorKind::Other => {
                                    if let StorageOp::Store(slot, _) | StorageOp::Clear(slot) = op {
                                        (hooks.storage)(StorageEvent::Failed(slot, e.to_string()));
                                    }
                                }
                                Err(e) => return Err(e),
                            }
                        }
                        (hooks.storage)(StorageEvent::Slots(d.suspend_slots()?));
                        next_keepalive = Instant::now();
                    }
                    if dirty {
                        d.set_brightness(config.brightness)?;
                        d.set_rotation(config.split_rotation().0)?;
                        d.set_display_in_sleep(config.display_in_sleep)?;
                        if config.offline {
                            d.set_realtime(false)?;
                        }
                        dirty = false;
                    }
                    if config.offline {
                        next_keepalive = now + KEEPALIVE_INTERVAL;
                        return Ok(());
                    }
                    if now >= next_keepalive {
                        d.keep_realtime_alive()?;
                        next_keepalive = now + KEEPALIVE_INTERVAL;
                    }
                    if send_due {
                        if composited_ready {
                            d.send_frame(&wire_buf)?;
                        } else if let Some(f) = playing.current()? {
                            d.send_frame(f)?;
                        }
                    }
                    Ok(())
                })();
                if send_due {
                    playing.advance(anim_min);
                }
                match result {
                    Ok(()) => set_status(match (&content_error, &loading) {
                        (Some(e), _) => Status::Error(e.clone()),
                        (None, Some(_)) => Status::Loading,
                        (None, None) => Status::Connected,
                    }),
                    Err(e) => {
                        set_status(Status::Error(e.to_string()));
                        dev = None;
                    }
                }
            }
        });
        Worker { tx, thread: Some(thread) }
    }

    pub fn apply(&self, config: Config) {
        let _ = self.tx.send(Msg::Config(config));
    }

    pub fn apply_pixel(&self, config: Config, project: PixelProject) {
        let _ = self.tx.send(Msg::ConfigWithPixel(config, project));
    }

    pub fn preview(&self, config: Config) {
        let _ = self.tx.send(Msg::Preview(config));
    }

    pub fn preview_pixel(&self, config: Config, size: u8, frame: PixelFrame, gx: Option<i16>, gy: Option<i16>) {
        let _ = self.tx.send(Msg::PreviewPixel(config, size, frame, gx, gy));
    }

    pub fn storage(&self, op: StorageOp) {
        let _ = self.tx.send(Msg::Storage(op));
    }

    pub fn reconnect(&self) {
        let _ = self.tx.send(Msg::Reconnect);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
