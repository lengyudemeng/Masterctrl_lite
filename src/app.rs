//! Tray-resident app: Chinese tray menu + Slint settings window around the worker.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};

use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{MouseButton, TrayIconBuilder, TrayIconEvent};

use crate::autostart;
use crate::config::Config;
use crate::gallery;
use crate::pixel;
use crate::pixel_art::{self, CropRegion, PixelFrame, PixelProject};
use crate::render::{self, SIZE};
use crate::slots;
use crate::stats;
use crate::video;
use crate::worker::{Hooks, Status, StorageEvent, StorageOp, Worker};

slint::include_modules!();

const SCREENS: [(&str, &str); 4] = [
    ("system", "监控表盘 (官方预设)"),
    ("pixel", "像素表盘 (点阵风格)"),
    ("clock", "数字时钟"),
    ("gallery", "图库媒体"),
];
const ROTATION_STEP: u16 = 30;
const CAROUSEL_INTERVALS: [u16; 5] = [5, 10, 15, 30, 60];

/// Tray menu items whose check marks mirror the config.
struct TrayMenu {
    open: MenuItem,
    overlay: CheckMenuItem,
    carousel: CheckMenuItem,
    offline: CheckMenuItem,
    reconnect: MenuItem,
    autostart: CheckMenuItem,
    quit: MenuItem,
    screens: Vec<CheckMenuItem>,
    rotations: Vec<CheckMenuItem>,
}

impl TrayMenu {
    fn build() -> (Menu, TrayMenu) {
        let open = MenuItem::new("打开控制台", true, None);
        let overlay = CheckMenuItem::new("媒体叠加监控数据", true, false, None);
        let carousel = CheckMenuItem::new("多画面自动轮播", true, false, None);
        let offline = CheckMenuItem::new("离线模式（冷头内置存储）", true, false, None);
        let reconnect = MenuItem::new("立即重连冷头", true, None);
        let autostart = CheckMenuItem::new("开机自动启动", true, autostart::is_enabled(), None);
        let quit = MenuItem::new("退出", true, None);
        let screens: Vec<_> = SCREENS.iter().map(|(_, label)| CheckMenuItem::new(*label, true, false, None)).collect();
        let rotations: Vec<_> = (0..360 / ROTATION_STEP)
            .map(|i| CheckMenuItem::new(format!("{}°", i * ROTATION_STEP), true, false, None))
            .collect();
        let rotation_menu = Submenu::new("画面旋转", true);
        for item in &rotations {
            rotation_menu.append(item).expect("append menu item");
        }
        let menu = Menu::new();
        menu.append(&open).expect("append menu item");
        menu.append(&PredefinedMenuItem::separator()).expect("append menu item");
        for item in &screens {
            menu.append(item).expect("append menu item");
        }
        menu.append(&rotation_menu).expect("append menu item");
        menu.append(&overlay).expect("append menu item");
        menu.append(&carousel).expect("append menu item");
        menu.append(&offline).expect("append menu item");
        menu.append(&reconnect).expect("append menu item");
        menu.append(&PredefinedMenuItem::separator()).expect("append menu item");
        menu.append(&autostart).expect("append menu item");
        menu.append(&quit).expect("append menu item");
        (menu, TrayMenu { open, overlay, carousel, offline, reconnect, autostart, quit, screens, rotations })
    }

    fn sync(&self, config: &Config) {
        for (item, (key, _)) in self.screens.iter().zip(SCREENS) {
            item.set_checked(config.screen == key && !config.carousel_enabled && !config.offline);
        }
        for (i, item) in self.rotations.iter().enumerate() {
            item.set_checked(config.rotation == i as u16 * ROTATION_STEP);
        }
        self.overlay.set_checked(config.overlay_enabled);
        self.carousel.set_checked(config.carousel_enabled);
        self.offline.set_checked(config.offline);
    }
}

/// Converts added files one at a time in the background.
struct Importer {
    tx: Sender<(PathBuf, Option<String>)>,
    queued: Arc<AtomicUsize>,
}

impl Importer {
    fn spawn() -> Importer {
        let (tx, rx) = mpsc::channel::<(PathBuf, Option<String>)>();
        let queued = Arc::new(AtomicUsize::new(0));
        let waiting = queued.clone();
        std::thread::spawn(move || {
            for (path, display_name) in rx {
                let left = waiting.fetch_sub(1, Ordering::Relaxed) - 1;
                let name = display_name
                    .clone()
                    .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_default();
                let progress_name = name.clone();
                let result = gallery::import(&path, display_name.as_deref(), move |p| {
                    let more = if left > 0 { format!(" (排队 {left})") } else { String::new() };
                    let text = format!("转换中: {progress_name} {:.0}%{more}", p * 100.0);
                    with_app(move |app| app.window.set_import_status(text.into()));
                });
                let done = waiting.load(Ordering::Relaxed) == 0;
                with_app(move |app| app.imported(&name, result, done));
            }
        });
        Importer { tx, queued }
    }

    fn add(&self, path: PathBuf, display_name: Option<String>) {
        self.queued.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send((path, display_name));
    }
}

/// Runs `f` on the UI thread with the app state.
fn with_app(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        APP.with(|a| {
            if let Some(app) = a.borrow().as_ref() {
                f(&mut app.borrow_mut());
            }
        })
    });
}

/// Loaded custom pixel project state (GIF/image import & gallery preset export).
struct PixelEditor {
    project: PixelProject,
    dirty: bool,
}

impl PixelEditor {
    fn new() -> Self {
        PixelEditor { project: PixelProject::load_or_default(), dirty: false }
    }

    fn current_frame(&self) -> PixelFrame {
        self.project
            .frames
            .first()
            .cloned()
            .unwrap_or_else(|| PixelFrame::blank(self.project.size, 120))
    }
}

const CROP_STAGE_PX: u32 = 360;
const CROP_PREVIEW_SIZE: f32 = 156.0;
const CROP_PREVIEW_RADIUS: f32 = 78.0;

#[derive(Clone, Copy)]
enum CropDrag {
    Move { grab_dx: f32, grab_dy: f32 },
    Resize { anchor_x: f32, anchor_y: f32 },
}

/// Active interactive crop session while the "Import Image / GIF" modal is open.
struct CropSession {
    path: PathBuf,
    file_name: String,
    poster: image::RgbaImage,
    fitted_bg: image::RgbaImage,
    off_x: f32,
    off_y: f32,
    scale: f32,
    crop: CropRegion,
    drag: Option<CropDrag>,
}

impl CropSession {
    fn new(path: PathBuf, poster: image::RgbaImage) -> Self {
        let (w, h) = poster.dimensions();
        let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Fit source image inside 216px centered inside the 360px stage so the user has room
        // to expand the crop box beyond the image edges (up to ~166% before stage auto-zooms).
        let base_box = 216.0f32;
        let scale = base_box / w.max(h).max(1) as f32;
        let disp_w = ((w as f32 * scale).round() as u32).clamp(1, CROP_STAGE_PX);
        let disp_h = ((h as f32 * scale).round() as u32).clamp(1, CROP_STAGE_PX);
        let fitted_bg = image::imageops::resize(&poster, disp_w, disp_h, image::imageops::FilterType::Triangle);
        let off_x = (CROP_STAGE_PX as f32 - disp_w as f32) * 0.5;
        let off_y = (CROP_STAGE_PX as f32 - disp_h as f32) * 0.5;
        let crop = CropRegion::centered(w, h);
        CropSession { path, file_name, poster, fitted_bg, off_x, off_y, scale, crop, drag: None }
    }

    /// Recomputes stage zoom when the crop box expands beyond the current stage margins.
    fn sync_stage_view(&mut self) {
        let (w, h) = self.poster.dimensions();
        let pad = 14.0f32;
        let span_max = (w.max(h) as f32).max(self.crop.side as f32);
        let ideal_scale = if self.crop.side as f32 * (216.0 / w.max(h).max(1) as f32) > CROP_STAGE_PX as f32 - pad * 2.0 {
            (CROP_STAGE_PX as f32 - pad * 2.0) / span_max.max(1.0)
        } else {
            216.0 / w.max(h).max(1) as f32
        };
        if (ideal_scale - self.scale).abs() > 0.002 {
            self.scale = ideal_scale;
            let disp_w = ((w as f32 * self.scale).round() as u32).clamp(1, CROP_STAGE_PX);
            let disp_h = ((h as f32 * self.scale).round() as u32).clamp(1, CROP_STAGE_PX);
            self.fitted_bg = image::imageops::resize(&self.poster, disp_w, disp_h, image::imageops::FilterType::Triangle);
            self.off_x = (CROP_STAGE_PX as f32 - disp_w as f32) * 0.5;
            self.off_y = (CROP_STAGE_PX as f32 - disp_h as f32) * 0.5;
        }
    }

    /// Maps normalized stage coordinates to unclamped source coordinates (can be negative or > w/h!).
    fn stage_to_src(&self, nx: f32, ny: f32) -> (f32, f32) {
        let sx = (nx.clamp(0.0, 1.0) * CROP_STAGE_PX as f32 - self.off_x) / self.scale;
        let sy = (ny.clamp(0.0, 1.0) * CROP_STAGE_PX as f32 - self.off_y) / self.scale;
        (sx, sy)
    }

    fn min_side(&self) -> f32 {
        let (w, h) = self.poster.dimensions();
        (w.min(h) as f32 * 0.15).max(8.0).min(w.min(h) as f32)
    }

    fn max_side(&self) -> f32 {
        let (w, h) = self.poster.dimensions();
        CropRegion::max_side(w, h) as f32
    }

    fn scale_pct(&self) -> f32 {
        let (w, h) = self.poster.dimensions();
        let ref_s = w.max(h).max(1) as f32;
        (self.crop.side as f32 / ref_s * 100.0).clamp(15.0, 220.0)
    }
}

#[derive(Clone, Copy)]
enum WidgetDrag {
    Cpu { dx: f32, dy: f32 },
    Gpu { dx: f32, dy: f32 },
}

/// Shared state on the UI thread.
struct App {
    /// Currently applied config (saved on disk & running on the physical cooler).
    config: Config,
    /// Draft config being edited in the UI; pushed to the cooler only on clicking「应用」.
    draft: Config,
    pixel_ed: PixelEditor,
    crop_session: Option<CropSession>,
    widget_drag: Option<WidgetDrag>,
    worker: Worker,
    window: AppWindow,
    tray: TrayMenu,
    importer: Importer,
    device_slots: Vec<bool>,
    storing: Vec<Option<Storing>>,
    notice_timer: slint::Timer,
    scale: f32,
    last_frame: Option<Vec<u8>>,
    preview_live: Arc<AtomicBool>,
    restore_timer: slint::Timer,
    placed: bool,
}

struct Storing {
    id: String,
    name: String,
    rotation: u16,
    uploading: bool,
    progress: f32,
}

impl App {
    /// Updates the local draft & live preview without pushing to the physical cooler yet.
    fn stage(&mut self, draft: Config) {
        self.draft = draft;
        if self.draft.screen == "pixel" && self.draft.pixel_style == 4 {
            let fr = self.pixel_ed.current_frame();
            self.worker.preview_pixel(self.draft.clone(), self.pixel_ed.project.size, fr, None, None);
            self.refresh_pixel_summary();
        } else {
            self.worker.preview(self.draft.clone());
        }
        load_into_window(&self.window, &self.draft);
        self.sync_selected_name();
        self.window.set_has_changes(self.draft != self.config || self.pixel_ed.dirty);
    }

    /// Commits the current draft to disk and pushes it to the physical cooler.
    fn apply_draft(&mut self) {
        let next = self.draft.clone();
        let push_pixel = next.screen == "pixel" && next.pixel_style == 4 || self.pixel_ed.dirty;
        if push_pixel {
            if let Err(e) = self.pixel_ed.project.save_default() {
                self.notify(format!("保存像素画布失败: {e}"));
            }
            self.pixel_ed.dirty = false;
            self.apply_with_pixel(next, Some(self.pixel_ed.project.clone()));
        } else {
            self.apply(next);
        }
        self.notify("已应用到冷头屏幕");
    }

    /// Saves, pushes to the worker and refreshes both UIs immediately.
    fn apply(&mut self, config: Config) {
        self.apply_with_pixel(config, None);
    }

    fn apply_with_pixel(&mut self, config: Config, project: Option<PixelProject>) {
        if let Err(e) = config.save() {
            self.notify(format!("保存配置失败: {e}"));
        }
        match project {
            Some(proj) => self.worker.apply_pixel(config.clone(), proj),
            None => self.worker.apply(config.clone()),
        }
        self.tray.sync(&config);
        load_into_window(&self.window, &config);
        let rotation_changed = config.split_rotation().1 != self.config.split_rotation().1;
        self.config = config.clone();
        self.draft = config;
        self.sync_selected_name();
        self.window.set_has_changes(self.pixel_ed.dirty);
        if rotation_changed {
            self.restore_rotated_slots();
        }
    }

    // --- Custom Pixel Import & Export ---

    fn refresh_pixel_summary(&self) {
        let grid_idx = match self.pixel_ed.project.size {
            s if s <= 16 => 0,
            s if s <= 32 => 1,
            _ => 2,
        };
        self.window.set_pixel_grid_index(grid_idx);
        let sz = self.pixel_ed.project.size;
        let frames = self.pixel_ed.project.frames.len();
        let text = if frames > 1 {
            format!("当前点阵：{sz}×{sz} · {frames} 帧动画")
        } else {
            format!("当前点阵：{sz}×{sz} · 静态图")
        };
        self.window.set_pixel_art_summary(text.into());
    }

    fn preview_current_pixel_frame(&self) {
        self.preview_current_pixel_frame_with_guides(None, None);
    }

    fn preview_current_pixel_frame_with_guides(&self, gx: Option<i16>, gy: Option<i16>) {
        if self.draft.screen == "pixel" && self.draft.pixel_style == 4 {
            let fr = self.pixel_ed.current_frame();
            self.worker.preview_pixel(self.draft.clone(), self.pixel_ed.project.size, fr, gx, gy);
        }
    }

    fn mark_pixel_dirty(&mut self) {
        self.pixel_ed.dirty = true;
        self.window.set_has_changes(true);
    }

    fn pixel_set_grid(&mut self, idx: i32) {
        let target = match idx {
            0 => 16,
            1 => 32,
            _ => 64,
        };
        if target == self.pixel_ed.project.size {
            return;
        }
        self.pixel_ed.project.resize_grid(target);
        self.mark_pixel_dirty();
        self.refresh_pixel_summary();
        self.preview_current_pixel_frame();
    }

    fn pixel_import_gif(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("选择要转为点阵像素动画的 GIF / 图片")
            .add_filter("GIF / 图片", &["gif", "webp", "png", "jpg", "jpeg", "bmp"])
            .pick_file()
        else {
            return;
        };
        self.notify("正在读取预览画面...");
        std::thread::spawn(move || {
            let res = pixel_art::load_preview_poster(&path);
            with_app(move |app| match res {
                Ok(poster) => {
                    let grid_idx = match app.pixel_ed.project.size {
                        s if s <= 16 => 0,
                        s if s <= 32 => 1,
                        _ => 2,
                    };
                    app.window.set_crop_grid_index(grid_idx);
                    app.window.set_crop_filter_index(0);
                    app.crop_session = Some(CropSession::new(path, poster));
                    app.window.set_crop_open(true);
                    app.window.set_notice("".into());
                    app.refresh_crop_ui();
                }
                Err(e) => app.notify(format!("读取失败: {e}")),
            });
        });
    }

    fn crop_target_size(&self) -> u8 {
        match self.window.get_crop_grid_index() {
            0 => 16,
            1 => 32,
            _ => 64,
        }
    }

    fn refresh_crop_ui(&self) {
        let Some(sess) = &self.crop_session else { return };
        let (sw, sh) = sess.poster.dimensions();
        let stage_rgba = pixel_art::render_crop_stage_rgba(
            &sess.fitted_bg,
            CROP_STAGE_PX,
            sess.off_x,
            sess.off_y,
            sess.scale,
            sess.crop,
        );
        let stage_buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&stage_rgba, CROP_STAGE_PX, CROP_STAGE_PX);
        self.window.set_crop_stage(Image::from_rgba8(stage_buf));
        self.window.set_crop_scale_pct(sess.scale_pct());
        self.window.set_crop_info(
            format!("{} · 原图 {}×{} · 选区 {}×{}", sess.file_name, sw, sh, sess.crop.side, sess.crop.side).into(),
        );

        // Live circular LED preview of the cropped selection
        let target_size = self.crop_target_size();
        let filter = if self.window.get_crop_filter_index() == 1 {
            image::imageops::FilterType::Nearest
        } else {
            image::imageops::FilterType::Triangle
        };
        let frame = pixel_art::image_to_pixel_frame(&sess.poster, target_size, filter, Some(sess.crop), 100);
        let (_, _, primary, accent) = pixel::palette_colors(self.draft.pixel_color_index);
        let (bg, grid_dim) = pixel::custom_bg_and_grid(&self.draft);
        let shape = pixel::DotShape::from_u8(self.draft.pixel_dot_shape);
        let canvas = pixel_art::render_frame_480(
            target_size,
            &frame,
            shape,
            self.draft.pixel_show_grid,
            self.draft.pixel_art_color_mode,
            bg,
            grid_dim,
            primary,
            accent,
        );
        let img = image::RgbaImage::from_raw(SIZE, SIZE, canvas.data().to_vec()).expect("480x480 preview");
        self.window.set_crop_preview(display_image(&img, CROP_PREVIEW_SIZE, CROP_PREVIEW_RADIUS, self.scale));
    }

    fn crop_wheel(&mut self, nx: f32, ny: f32, dir: i32) {
        let Some(sess) = self.crop_session.as_mut() else { return };
        let (w, h) = sess.poster.dimensions();
        let max_s = sess.max_side();
        let min_s = sess.min_side();
        let old_s = sess.crop.side as f32;
        // dir > 0 (scroll up) = zoom IN (smaller crop square); dir < 0 = zoom OUT (larger than image!)
        let new_s = if dir > 0 { old_s * 0.90 } else { old_s / 0.90 }.clamp(min_s, max_s);
        if (new_s - old_s).abs() < 0.5 {
            return;
        }
        let (sx, sy) = sess.stage_to_src(nx, ny);
        let rel_x = ((sx - sess.crop.x as f32) / old_s.max(1.0)).clamp(0.0, 1.0);
        let rel_y = ((sy - sess.crop.y as f32) / old_s.max(1.0)).clamp(0.0, 1.0);
        let nx0 = (sx - rel_x * new_s).round() as i32;
        let ny0 = (sy - rel_y * new_s).round() as i32;
        sess.crop = CropRegion { x: nx0, y: ny0, side: new_s.round().max(1.0) as u32 }.clamped(w, h);
        sess.sync_stage_view();
        self.refresh_crop_ui();
    }

    // --- Draggable CPU / GPU Modules on the Left Circular Preview (Grid-Snapped + Magnetic Auto-Align) ---

    fn preview_pointer_down(&mut self, nx: f32, ny: f32) {
        if self.draft.screen != "pixel" || self.draft.pixel_style != 4 {
            return;
        }
        let px = nx.clamp(0.0, 1.0) * SIZE as f32;
        let py = ny.clamp(0.0, 1.0) * SIZE as f32;

        let cpu_dist = if self.draft.pixel_art_show_cpu {
            let dx = px - self.draft.pixel_art_cpu_x as f32;
            let dy = py - self.draft.pixel_art_cpu_y as f32;
            Some((dx * dx + dy * dy).sqrt())
        } else {
            None
        };
        let gpu_dist = if self.draft.pixel_art_show_gpu {
            let dx = px - self.draft.pixel_art_gpu_x as f32;
            let dy = py - self.draft.pixel_art_gpu_y as f32;
            Some((dx * dx + dy * dy).sqrt())
        } else {
            None
        };

        let pick = match (cpu_dist, gpu_dist) {
            (Some(cd), Some(gd)) if cd <= gd => Some(WidgetDrag::Cpu {
                dx: px - self.draft.pixel_art_cpu_x as f32,
                dy: py - self.draft.pixel_art_cpu_y as f32,
            }),
            (Some(_), Some(_)) => Some(WidgetDrag::Gpu {
                dx: px - self.draft.pixel_art_gpu_x as f32,
                dy: py - self.draft.pixel_art_gpu_y as f32,
            }),
            (Some(_), None) => Some(WidgetDrag::Cpu {
                dx: px - self.draft.pixel_art_cpu_x as f32,
                dy: py - self.draft.pixel_art_cpu_y as f32,
            }),
            (None, Some(_)) => Some(WidgetDrag::Gpu {
                dx: px - self.draft.pixel_art_gpu_x as f32,
                dy: py - self.draft.pixel_art_gpu_y as f32,
            }),
            (None, None) => None,
        };
        self.widget_drag = pick;
    }

    fn preview_pointer_move(&mut self, nx: f32, ny: f32) {
        let Some(drag) = self.widget_drag else { return };
        let px = nx.clamp(0.0, 1.0) * SIZE as f32;
        let py = ny.clamp(0.0, 1.0) * SIZE as f32;
        let pitch = SIZE as f32 / pixel_art::normalize_size(self.pixel_ed.project.size) as f32;
        const SNAP_PX: f32 = 18.0;

        let (raw_x, raw_y, peer) = match drag {
            WidgetDrag::Cpu { dx, dy } => (
                (px - dx).clamp(72.0, 408.0),
                (py - dy).clamp(56.0, 424.0),
                self.draft.pixel_art_show_gpu.then_some((self.draft.pixel_art_gpu_x, self.draft.pixel_art_gpu_y)),
            ),
            WidgetDrag::Gpu { dx, dy } => (
                (px - dx).clamp(72.0, 408.0),
                (py - dy).clamp(56.0, 424.0),
                self.draft.pixel_art_show_cpu.then_some((self.draft.pixel_art_cpu_x, self.draft.pixel_art_cpu_y)),
            ),
        };

        // Magnetic auto-align to center axis (240) or sibling widget axis; otherwise snap to pixel grid
        let (snapped_x, guide_x) = if (raw_x - 240.0).abs() <= SNAP_PX {
            (240i16, Some(240i16))
        } else if let Some((px_peer, _)) = peer
            && (raw_x - px_peer as f32).abs() <= SNAP_PX
        {
            (px_peer, Some(px_peer))
        } else {
            (((raw_x / pitch).round() * pitch).round().clamp(72.0, 408.0) as i16, None)
        };

        let (snapped_y, guide_y) = if (raw_y - 240.0).abs() <= SNAP_PX {
            (240i16, Some(240i16))
        } else if let Some((_, py_peer)) = peer
            && (raw_y - py_peer as f32).abs() <= SNAP_PX
        {
            (py_peer, Some(py_peer))
        } else {
            (((raw_y / pitch).round() * pitch).round().clamp(56.0, 424.0) as i16, None)
        };

        let mut next = self.draft.clone();
        match drag {
            WidgetDrag::Cpu { .. } => {
                next.pixel_art_cpu_x = snapped_x;
                next.pixel_art_cpu_y = snapped_y;
            }
            WidgetDrag::Gpu { .. } => {
                next.pixel_art_gpu_x = snapped_x;
                next.pixel_art_gpu_y = snapped_y;
            }
        }
        self.draft = next;
        self.preview_current_pixel_frame_with_guides(guide_x, guide_y);
        self.window.set_has_changes(self.draft != self.config || self.pixel_ed.dirty);
    }

    fn preview_pointer_up(&mut self) {
        if self.widget_drag.take().is_some() {
            // Clear preview-only magnetic guide lines once released
            self.preview_current_pixel_frame_with_guides(None, None);
        }
    }

    fn pixel_reset_widgets(&mut self) {
        let mut c = self.draft.clone();
        c.pixel_art_cpu_x = 240;
        c.pixel_art_cpu_y = 112;
        c.pixel_art_gpu_x = 240;
        c.pixel_art_gpu_y = 368;
        self.stage(c);
    }

    fn pixel_set_bg(&mut self, r: i32, g: i32, b: i32) {
        let mut c = self.draft.clone();
        c.pixel_art_bg_r = r.clamp(0, 255) as u8;
        c.pixel_art_bg_g = g.clamp(0, 255) as u8;
        c.pixel_art_bg_b = b.clamp(0, 255) as u8;
        self.stage(c);
    }

    fn crop_pointer_down(&mut self, nx: f32, ny: f32) {
        let Some(sess) = self.crop_session.as_mut() else { return };
        let px = nx.clamp(0.0, 1.0) * CROP_STAGE_PX as f32;
        let py = ny.clamp(0.0, 1.0) * CROP_STAGE_PX as f32;
        let rx0 = sess.off_x + sess.crop.x as f32 * sess.scale;
        let ry0 = sess.off_y + sess.crop.y as f32 * sess.scale;
        let rside = sess.crop.side as f32 * sess.scale;
        let rx1 = rx0 + rside;
        let ry1 = ry0 + rside;

        let corners = [
            ((rx0, ry0), (sess.crop.x + sess.crop.side as i32, sess.crop.y + sess.crop.side as i32)),
            ((rx1, ry0), (sess.crop.x, sess.crop.y + sess.crop.side as i32)),
            ((rx0, ry1), (sess.crop.x + sess.crop.side as i32, sess.crop.y)),
            ((rx1, ry1), (sess.crop.x, sess.crop.y)),
        ];
        for ((hx, hy), (ax, ay)) in corners {
            if (px - hx).abs() <= 14.0 && (py - hy).abs() <= 14.0 {
                sess.drag = Some(CropDrag::Resize { anchor_x: ax as f32, anchor_y: ay as f32 });
                return;
            }
        }

        let (sx, sy) = sess.stage_to_src(nx, ny);
        if px >= rx0 && px <= rx1 && py >= ry0 && py <= ry1 {
            sess.drag = Some(CropDrag::Move { grab_dx: sx - sess.crop.x as f32, grab_dy: sy - sess.crop.y as f32 });
        } else {
            // Clicked outside box: start dragging a brand-new square selection from this point
            sess.drag = Some(CropDrag::Resize { anchor_x: sx, anchor_y: sy });
        }
    }

    fn crop_pointer_move(&mut self, nx: f32, ny: f32) {
        let Some(sess) = self.crop_session.as_mut() else { return };
        let Some(drag) = sess.drag else { return };
        let (w, h) = sess.poster.dimensions();
        let (sx, sy) = sess.stage_to_src(nx, ny);
        match drag {
            CropDrag::Move { grab_dx, grab_dy } => {
                let side = sess.crop.side;
                let nx0 = (sx - grab_dx).round() as i32;
                let ny0 = (sy - grab_dy).round() as i32;
                sess.crop = CropRegion { x: nx0, y: ny0, side }.clamped(w, h);
            }
            CropDrag::Resize { anchor_x, anchor_y } => {
                let dx = sx - anchor_x;
                let dy = sy - anchor_y;
                let min_s = sess.min_side();
                let max_s = sess.max_side();
                let side = dx.abs().max(dy.abs()).clamp(min_s, max_s);
                let x0 = if dx >= 0.0 { anchor_x } else { anchor_x - side };
                let y0 = if dy >= 0.0 { anchor_y } else { anchor_y - side };
                sess.crop = CropRegion {
                    x: x0.round() as i32,
                    y: y0.round() as i32,
                    side: side.round().max(1.0) as u32,
                }
                .clamped(w, h);
            }
        }
        self.refresh_crop_ui();
    }

    fn crop_pointer_up(&mut self) {
        if let Some(sess) = self.crop_session.as_mut() {
            sess.drag = None;
            sess.sync_stage_view();
        }
        self.refresh_crop_ui();
    }

    fn crop_scale_changed(&mut self) {
        let pct = self.window.get_crop_scale_pct().clamp(15.0, 220.0);
        if let Some(sess) = self.crop_session.as_mut() {
            let (w, h) = sess.poster.dimensions();
            let ref_s = w.max(h).max(1) as f32;
            let new_side = (ref_s * pct / 100.0).round().clamp(sess.min_side(), sess.max_side()) as u32;
            let cx = sess.crop.x as f32 + sess.crop.side as f32 * 0.5;
            let cy = sess.crop.y as f32 + sess.crop.side as f32 * 0.5;
            let x0 = (cx - new_side as f32 * 0.5).round() as i32;
            let y0 = (cy - new_side as f32 * 0.5).round() as i32;
            sess.crop = CropRegion { x: x0, y: y0, side: new_side }.clamped(w, h);
            sess.sync_stage_view();
        }
        self.refresh_crop_ui();
    }

    fn crop_reset(&mut self) {
        if let Some(sess) = self.crop_session.as_mut() {
            let (w, h) = sess.poster.dimensions();
            sess.crop = CropRegion::centered(w, h);
            sess.sync_stage_view();
        }
        self.refresh_crop_ui();
    }

    fn crop_cancel(&mut self) {
        self.crop_session = None;
        self.window.set_crop_open(false);
    }

    fn crop_confirm(&mut self) {
        let Some(sess) = self.crop_session.take() else { return };
        self.window.set_crop_open(false);
        let target_size = self.crop_target_size();
        let sharp_nearest = self.window.get_crop_filter_index() == 1;
        let path = sess.path;
        let crop = sess.crop;
        self.notify("正在按选区转换为像素点阵...");
        std::thread::spawn(move || {
            let res = pixel_art::import_media_to_pixel_cropped(&path, target_size, sharp_nearest, Some(crop));
            with_app(move |app| match res {
                Ok(proj) => {
                    let count = proj.frames.len();
                    let sz = proj.size;
                    app.pixel_ed.project = proj;
                    app.mark_pixel_dirty();
                    app.refresh_pixel_summary();
                    app.preview_current_pixel_frame();
                    app.notify(format!("已导入 {count} 帧 ({sz}×{sz})，点击「应用」写入冷头"));
                }
                Err(e) => app.notify(format!("转换失败: {e}")),
            });
        });
    }

    fn pixel_export_to_gallery(&mut self) {
        let project = self.pixel_ed.project.clone();
        let cfg = self.draft.clone();
        self.notify("正在导出像素动画至图库...");
        std::thread::spawn(move || {
            let (_, _, primary, accent) = pixel::palette_colors(cfg.pixel_color_index);
            let (bg, grid_dim) = pixel::custom_bg_and_grid(&cfg);
            let shape = pixel::DotShape::from_u8(cfg.pixel_dot_shape);
            let mut frames = Vec::with_capacity(project.frames.len());
            let mut poster = None;
            for fr in &project.frames {
                let canvas = pixel_art::render_frame_480(
                    project.size,
                    fr,
                    shape,
                    cfg.pixel_show_grid,
                    cfg.pixel_art_color_mode,
                    bg,
                    grid_dim,
                    primary,
                    accent,
                );
                if poster.is_none() {
                    poster = Some(canvas.clone());
                }
                let wire = render::to_jpeg(&canvas);
                let delay = if project.frames.len() > 1 {
                    pixel_art::scaled_delay(fr.delay_ms, cfg.pixel_art_speed)
                } else {
                    std::time::Duration::ZERO
                };
                frames.push((wire, delay));
            }
            let poster = poster.unwrap_or_else(|| render::new_canvas(bg));
            let name = format!("像素作品 {}x{} ({}帧)", project.size, project.size, project.frames.len());
            let res = gallery::save_frames(&name, &frames, &poster);
            with_app(move |app| match res {
                Ok(_) => {
                    app.refresh_gallery();
                    app.notify("已导出至「图库媒体」，可在图库中拖拽进离线 5 槽");
                }
                Err(e) => app.notify(format!("导出失败: {e}")),
            });
        });
    }

    fn sync_selected_name(&self) {
        let name = self
            .draft
            .item
            .as_deref()
            .and_then(|id| gallery::list().into_iter().find(|i| i.id == id).map(|i| i.name))
            .unwrap_or_default();
        self.window.set_selected_name(name.into());
    }

    fn restore_rotated_slots(&mut self) {
        let rotation = self.config.split_rotation().1 as u16;
        let items = gallery::list();
        for slot in 0..slots::COUNT {
            let Some((id, stored)) = slots::source(slot) else { continue };
            if stored == rotation || self.device_slots.get(slot) != Some(&true) {
                continue;
            }
            if items.iter().any(|i| i.id == id) {
                self.store_slot(slot, id);
            } else {
                self.notify(format!("槽位 {} 的原素材已不在图库中，无法按新角度重新导出", slot + 1));
            }
        }
    }

    fn show(&mut self) {
        let _ = self.window.show();
        if !std::mem::replace(&mut self.placed, true) {
            center(self.window.window());
        }
        self.window.window().set_minimized(false);
        self.preview_live.store(true, Ordering::Relaxed);
        self.rescale();
        self.notice_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(200), || {
            with_app(|app| app.rescale());
        });
    }

    fn rescale(&mut self) {
        let scale = self.window.window().scale_factor();
        if scale == self.scale {
            return;
        }
        self.scale = scale;
        self.window.set_preview_shadow(soft_shadow(scale));
        if let Some(frame) = self.last_frame.take() {
            self.set_preview_frame(frame);
        }
        self.refresh_gallery();
        self.refresh_slots();
    }

    fn set_preview_frame(&mut self, rgba: Vec<u8>) {
        if self.window.window().is_minimized() {
            self.last_frame = Some(rgba);
            self.preview_live.store(false, Ordering::Relaxed);
            self.restore_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), || {
                with_app(|app| app.resume_preview());
            });
            return;
        }
        let img = image::RgbaImage::from_raw(SIZE, SIZE, rgba).expect("preview frame size");
        self.window.set_preview(display_image(&img, PREVIEW_SIZE, PREVIEW_RADIUS, self.scale));
        self.last_frame = Some(img.into_raw());
    }

    fn resume_preview(&mut self) {
        if !self.window.window().is_visible() {
            self.restore_timer.stop();
        } else if !self.window.window().is_minimized() {
            self.restore_timer.stop();
            self.preview_live.store(true, Ordering::Relaxed);
            if let Some(frame) = self.last_frame.take() {
                self.set_preview_frame(frame);
            }
        }
    }

    fn notify(&self, text: impl Into<String>) {
        self.window.set_notice(text.into().into());
        let weak = self.window.as_weak();
        self.notice_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(6), move || {
            if let Some(w) = weak.upgrade() {
                w.set_notice("".into());
            }
        });
    }

    fn refresh_gallery(&mut self) {
        let items = gallery::list();
        if let Some(id) = &self.config.item
            && !items.iter().any(|i| &i.id == id)
        {
            let c = Config { item: None, ..self.config.clone() };
            self.apply(c);
        }
        let bytes: u64 = items.iter().map(|i| i.bytes).sum();
        let tiles: Vec<GalleryTile> = items
            .iter()
            .map(|item| GalleryTile {
                id: item.id.as_str().into(),
                name: item.name.as_str().into(),
                thumb: gallery::thumbnail_image(&item.id)
                    .map_or_else(Image::default, |img| display_image(&img, TILE_SIZE, TILE_RADIUS, self.scale)),
                badge: if item.is_animated() {
                    let secs = item.duration.as_secs_f32().round() as u64;
                    format!("{}:{:02}", secs / 60, secs % 60).into()
                } else {
                    "".into()
                },
            })
            .collect();
        let summary = if items.is_empty() { String::new() } else { format!("共 {} 项 · {:.1} MB", items.len(), bytes as f32 / 1e6) };
        self.window.set_gallery_summary(summary.into());
        self.window.set_tiles(ModelRc::new(VecModel::from(tiles)));
        self.sync_selected_name();
    }

    fn imported(&mut self, name: &str, result: Result<String, String>, queue_done: bool) {
        if queue_done {
            self.window.set_import_status("".into());
        }
        self.refresh_gallery();
        match result {
            Ok(id) if self.draft.item.is_none() => {
                let c = Config { item: Some(id), ..self.draft.clone() };
                self.stage(c);
            }
            Ok(_) => {}
            Err(e) => self.notify(format!("{name}: 转换失败 ({e})")),
        }
    }

    fn select_item(&mut self, id: &str) {
        let c = Config {
            item: Some(id.to_string()),
            screen: "gallery".into(),
            carousel_enabled: false,
            ..self.draft.clone()
        };
        self.stage(c);
    }

    fn delete_item(&mut self, id: &str) {
        if self.config.item.as_deref() == Some(id) {
            let c = Config { item: None, ..self.config.clone() };
            self.apply(c);
        } else if self.draft.item.as_deref() == Some(id) {
            let c = Config { item: None, ..self.draft.clone() };
            self.stage(c);
        }
        let id = id.to_string();
        std::thread::spawn(move || {
            let mut result = gallery::remove(&id);
            for _ in 0..10 {
                if result.is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
                result = gallery::remove(&id);
            }
            with_app(move |app| {
                if let Err(e) = result {
                    app.notify(format!("删除失败: {e}"));
                }
                app.refresh_gallery();
            });
        });
    }

    fn refresh_slots(&self) {
        let tiles: Vec<SlotTile> = (0..slots::COUNT)
            .map(|i| {
                let name = slots::name(i).unwrap_or_default();
                let thumb = if name.is_empty() { Image::default() } else { load_image(&slots::thumb_path(i), SLOT_SIZE, self.scale) };
                let job = self.storing[i].as_ref();
                SlotTile {
                    thumb,
                    name: name.into(),
                    filled: self.device_slots.get(i).copied().unwrap_or(false),
                    busy: job.is_some(),
                    phase: match job {
                        Some(j) if j.uploading => "上传中".into(),
                        Some(_) => "转换中".into(),
                        None => "".into(),
                    },
                    progress: job.map_or(0.0, |j| j.progress),
                }
            })
            .collect();
        self.window.set_slots(ModelRc::new(VecModel::from(tiles)));
    }

    fn store_slot(&mut self, slot: usize, id: String) {
        if self.storing[slot].is_some() {
            return;
        }
        let name = gallery::list().into_iter().find(|i| i.id == id).map(|i| i.name).unwrap_or_default();
        let rotation = self.config.split_rotation().1 as u16;
        self.storing[slot] = Some(Storing { id: id.clone(), name, rotation, uploading: false, progress: 0.0 });
        self.refresh_slots();
        std::thread::spawn(move || {
            let exported = gallery::export(&id, rotation, &gallery::export_dir(), |p| {
                with_app(move |app| app.store_progress(slot, false, p));
            });
            with_app(move |app| match exported {
                Ok(file) => app.worker.storage(StorageOp::Store(slot, file)),
                Err(e) => app.storage_event(StorageEvent::Failed(slot, e)),
            });
        });
    }

    fn store_progress(&mut self, slot: usize, uploading: bool, progress: f32) {
        if let Some(job) = self.storing[slot].as_mut() {
            job.uploading = uploading;
            job.progress = progress;
            self.refresh_slots();
        }
    }

    fn clear_slot(&mut self, slot: usize) {
        slots::forget(slot);
        self.worker.storage(StorageOp::Clear(slot));
    }

    fn toggle_offline(&mut self) {
        let c = Config { offline: !self.draft.offline, ..self.draft.clone() };
        self.stage(c);
    }

    fn toggle_display_in_sleep(&mut self) {
        let c = Config { display_in_sleep: !self.draft.display_in_sleep, ..self.draft.clone() };
        self.stage(c);
    }

    fn storage_event(&mut self, event: StorageEvent) {
        match event {
            StorageEvent::Slots(filled) => {
                for (i, f) in filled.iter().enumerate() {
                    if !f && self.storing.get(i).is_some_and(Option::is_none) {
                        slots::forget(i);
                    }
                }
                self.device_slots = filled;
            }
            StorageEvent::Uploading(slot, p) => return self.store_progress(slot, true, p),
            StorageEvent::Stored(slot) => {
                if let Some(Storing { id, name, rotation, .. }) = self.storing[slot].take() {
                    let _ = std::fs::remove_dir_all(gallery::export_dir().join(&id));
                    if let Err(e) = slots::record(slot, &id, &name, rotation) {
                        self.notify(format!("记录槽位信息失败: {e}"));
                    }
                }
            }
            StorageEvent::Failed(slot, e) => {
                self.storing[slot] = None;
                self.notify(format!("槽位 {} 写入失败: {e}", slot + 1));
            }
        }
        self.refresh_slots();
    }

    fn set_autostart(&self, enabled: bool) {
        if let Err(e) = autostart::set_enabled(enabled) {
            self.notify(format!("设置开机自启失败: {e}"));
        }
        let actual = autostart::is_enabled();
        self.tray.autostart.set_checked(actual);
        self.window.set_autostart(actual);
    }

    fn handle_menu(&mut self, id: &MenuId) {
        if id == self.tray.open.id() {
            self.show();
        } else if id == self.tray.overlay.id() {
            let c = Config { overlay_enabled: !self.config.overlay_enabled, ..self.config.clone() };
            self.apply(c);
        } else if id == self.tray.carousel.id() {
            let c = Config { carousel_enabled: !self.config.carousel_enabled, ..self.config.clone() };
            self.apply(c);
        } else if id == self.tray.offline.id() {
            let c = Config { offline: !self.config.offline, ..self.config.clone() };
            self.apply(c);
        } else if id == self.tray.reconnect.id() {
            self.worker.reconnect();
            self.notify("正在重新连接冷头...");
        } else if id == self.tray.autostart.id() {
            self.set_autostart(self.tray.autostart.is_checked());
        } else if id == self.tray.quit.id() {
            let _ = slint::quit_event_loop();
        } else if let Some(i) = self.tray.screens.iter().position(|m| m.id() == id) {
            let mut c = self.config.clone();
            c.screen = SCREENS[i].0.into();
            c.carousel_enabled = false;
            c.offline = false;
            self.apply(c);
        } else if let Some(i) = self.tray.rotations.iter().position(|m| m.id() == id) {
            let c = Config { rotation: i as u16 * ROTATION_STEP, ..self.config.clone() };
            self.apply(c);
        }
    }

    fn select_preset(&mut self, style: i32) {
        let c = Config {
            layout_style: style.clamp(0, 5) as u8,
            screen: "system".into(),
            offline: false,
            carousel_enabled: false,
            ..self.draft.clone()
        };
        self.stage(c);
    }

    fn select_play_mode(&mut self, mode: i32) {
        let mut c = self.draft.clone();
        c.offline = false;
        match mode {
            4 => c.carousel_enabled = true,
            m => {
                c.carousel_enabled = false;
                c.screen = SCREENS[(m.max(0) as usize).min(SCREENS.len() - 1)].0.into();
            }
        }
        self.stage(c);
    }

    fn import_official_presets(&mut self) {
        let cm_root = PathBuf::from(r"C:\Program Files\Cooler Master\MasterControl");
        let lcd_dir = cm_root.join(r"MasterControl\resources\LCDImages");

        // Curated 480x480 Atmos II circular official presets ONLY (excludes 960x480 Core rectangular strips,
        // internal shader layers like HexSpec/background.gif & Dual/DoubleCircle.mp4, and duplicate static frames).
        let curated: [(&str, &str); 17] = [
            (r"assets\DeviceLogo\atmosv2_LogoPreview.mp4", "官方·龙影二代Logo"),
            ("LCD-A.gif", "官方·酷冷吉祥物"),
            ("LCD-B.jpg", "官方·酷冷六边形"),
            ("LCD-C.gif", "官方·Make It Yours"),
            ("LCD-D.gif", "官方·粒子点阵"),
            ("LCD-cm-1.gif", "官方·吉祥物表情 1"),
            ("LCD-cm-2.gif", "官方·吉祥物表情 2"),
            ("LCD-cm-3.gif", "官方·吉祥物表情 3"),
            ("LCD-cm-4.gif", "官方·吉祥物表情 4"),
            ("LCD-cm-5.gif", "官方·吉祥物表情 5"),
            ("LCD-cm-6.gif", "官方·吉祥物表情 6"),
            ("LCD-mood-1.gif", "官方·心情表情 1"),
            ("LCD-mood-2.gif", "官方·心情表情 2"),
            ("LCD-mood-3.gif", "官方·心情表情 3"),
            ("LCD-mood-4.gif", "官方·心情表情 4"),
            ("LCD-mood-5.gif", "官方·心情表情 5"),
            ("LCD-mood-6.gif", "官方·心情表情 6"),
        ];

        let mut candidates: Vec<(PathBuf, String)> = Vec::new();
        for (rel, label) in curated {
            let p = if rel.contains('\\') { cm_root.join(rel) } else { lcd_dir.join(rel) };
            if p.exists() {
                candidates.push((p, label.to_string()));
            }
        }
        if candidates.is_empty() {
            self.notify("未在本机找到酷冷至尊官方 MasterControl 素材目录");
            return;
        }
        let existing: std::collections::HashSet<String> = gallery::list().into_iter().map(|i| i.name).collect();
        let mut added = 0usize;
        for (path, label) in candidates {
            if !existing.contains(&label) {
                self.importer.add(path, Some(label));
                added += 1;
            }
        }
        if added == 0 {
            self.notify("所有龙影二代官方圆形素材均已在图库中");
        } else {
            self.notify(format!("正在后台导入 {added} 个龙影二代官方圆形素材..."));
        }
    }

    fn from_window(&self) -> Config {
        let w = &self.window;
        let interval_idx = (w.get_carousel_interval_index().max(0) as usize).min(CAROUSEL_INTERVALS.len() - 1);
        Config {
            screen: SCREENS[(w.get_screen_index().max(0) as usize).min(SCREENS.len() - 1)].0.into(),
            brightness: w.get_brightness().round().clamp(0.0, 100.0) as u8,
            rotation: (w.get_rotation_index().max(0) as u16 % 12) * ROTATION_STEP,
            layout_style: w.get_layout_style().clamp(0, 5) as u8,
            theme_index: w.get_theme_index().clamp(0, 5) as u8,
            slot1_metric: w.get_slot1_metric().clamp(0, 4) as u8,
            slot2_metric: w.get_slot2_metric().clamp(0, 4) as u8,
            show_cpu_temp: w.get_show_cpu_temp(),
            show_cpu: w.get_show_cpu(),
            show_gpu_temp: w.get_show_gpu_temp(),
            show_gpu_load: w.get_show_gpu_load(),
            show_mem: w.get_show_mem(),
            show_clock: w.get_show_clock(),
            warn_temp: w.get_warn_temp().round().clamp(60.0, 95.0) as u8,
            custom_text: w.get_custom_text().to_string(),
            pixel_style: w.get_pixel_style().clamp(0, 4) as u8,
            pixel_dot_shape: w.get_pixel_dot_shape().clamp(0, 2) as u8,
            pixel_color_index: w.get_pixel_color_index().clamp(0, 5) as u8,
            pixel_icon: w.get_pixel_icon().clamp(0, 4) as u8,
            pixel_show_grid: w.get_pixel_show_grid(),
            pixel_art_color_mode: w.get_pixel_art_color_mode().clamp(0, 2) as u8,
            pixel_art_speed: w.get_pixel_art_speed().clamp(0, 3) as u8,
            pixel_art_hud: w.get_pixel_art_hud().clamp(0, 2) as u8,
            pixel_art_bg_r: w.get_pixel_bg_r().clamp(0, 255) as u8,
            pixel_art_bg_g: w.get_pixel_bg_g().clamp(0, 255) as u8,
            pixel_art_bg_b: w.get_pixel_bg_b().clamp(0, 255) as u8,
            pixel_art_show_cpu: w.get_pixel_art_show_cpu(),
            pixel_art_cpu_mode: w.get_pixel_art_cpu_mode().clamp(0, 1) as u8,
            pixel_art_show_gpu: w.get_pixel_art_show_gpu(),
            pixel_art_gpu_mode: w.get_pixel_art_gpu_mode().clamp(0, 1) as u8,
            pixel_art_widget_scale: w.get_pixel_art_widget_scale().clamp(0, 2) as u8,
            overlay_enabled: w.get_overlay_enabled(),
            overlay_mode: w.get_overlay_mode().clamp(0, 3) as u8,
            overlay_position: w.get_overlay_position().clamp(0, 2) as u8,
            overlay_dim: w.get_overlay_dim().round().clamp(0.0, 80.0) as u8,
            overlay_scale: w.get_overlay_scale().round().clamp(70.0, 140.0) as u8,
            overlay_color_index: w.get_overlay_color_index().clamp(0, 4) as u8,
            carousel_enabled: w.get_carousel_enabled(),
            carousel_interval_secs: CAROUSEL_INTERVALS[interval_idx],
            carousel_include_system: w.get_carousel_include_system(),
            carousel_include_pixel: w.get_carousel_include_pixel(),
            carousel_include_clock: w.get_carousel_include_clock(),
            carousel_include_gallery: w.get_carousel_include_gallery(),
            ..self.draft.clone()
        }
    }
}

fn interval_to_index(secs: u16) -> i32 {
    CAROUSEL_INTERVALS
        .iter()
        .enumerate()
        .min_by_key(|&(_, &v)| v.abs_diff(secs))
        .map_or(2, |(i, _)| i as i32)
}

fn load_into_window(w: &AppWindow, c: &Config) {
    let screen = SCREENS.iter().position(|(k, _)| *k == c.screen).unwrap_or(0);
    w.set_screen_index(screen as i32);
    w.set_brightness(c.brightness as f32);
    w.set_rotation_index((c.rotation / ROTATION_STEP) as i32);
    w.set_selected_id(c.item.as_deref().unwrap_or("").into());
    w.set_offline(c.offline);
    w.set_display_in_sleep(c.display_in_sleep);
    w.set_autostart(autostart::is_enabled());

    w.set_layout_style(c.layout_style as i32);
    w.set_theme_index(c.theme_index as i32);
    w.set_slot1_metric(c.slot1_metric as i32);
    w.set_slot2_metric(c.slot2_metric as i32);
    w.set_show_cpu_temp(c.show_cpu_temp);
    w.set_show_cpu(c.show_cpu);
    w.set_show_gpu_temp(c.show_gpu_temp);
    w.set_show_gpu_load(c.show_gpu_load);
    w.set_show_mem(c.show_mem);
    w.set_show_clock(c.show_clock);
    w.set_warn_temp(c.warn_temp as f32);
    if w.get_custom_text().as_str() != c.custom_text {
        w.set_custom_text(c.custom_text.as_str().into());
    }

    w.set_pixel_style(c.pixel_style as i32);
    w.set_pixel_dot_shape(c.pixel_dot_shape as i32);
    w.set_pixel_color_index(c.pixel_color_index as i32);
    w.set_pixel_icon(c.pixel_icon as i32);
    w.set_pixel_show_grid(c.pixel_show_grid);
    w.set_pixel_art_color_mode(c.pixel_art_color_mode as i32);
    w.set_pixel_art_speed(c.pixel_art_speed as i32);
    w.set_pixel_art_hud(c.pixel_art_hud as i32);
    w.set_pixel_bg_r(c.pixel_art_bg_r as i32);
    w.set_pixel_bg_g(c.pixel_art_bg_g as i32);
    w.set_pixel_bg_b(c.pixel_art_bg_b as i32);
    w.set_pixel_art_show_cpu(c.pixel_art_show_cpu);
    w.set_pixel_art_cpu_mode(c.pixel_art_cpu_mode as i32);
    w.set_pixel_art_show_gpu(c.pixel_art_show_gpu);
    w.set_pixel_art_gpu_mode(c.pixel_art_gpu_mode as i32);
    w.set_pixel_art_widget_scale(c.pixel_art_widget_scale as i32);

    w.set_overlay_enabled(c.overlay_enabled);
    w.set_overlay_mode(c.overlay_mode as i32);
    w.set_overlay_position(c.overlay_position as i32);
    w.set_overlay_dim(c.overlay_dim as f32);
    w.set_overlay_scale(c.overlay_scale as f32);
    w.set_overlay_color_index(c.overlay_color_index as i32);

    w.set_carousel_enabled(c.carousel_enabled);
    w.set_carousel_interval_index(interval_to_index(c.carousel_interval_secs));
    w.set_carousel_include_system(c.carousel_include_system);
    w.set_carousel_include_pixel(c.carousel_include_pixel);
    w.set_carousel_include_clock(c.carousel_include_clock);
    w.set_carousel_include_gallery(c.carousel_include_gallery);
}

const PREVIEW_SIZE: f32 = 212.0;
const PREVIEW_RADIUS: f32 = 106.0;
const TILE_SIZE: f32 = 92.0;
const SLOT_SIZE: f32 = 92.0;
const TILE_RADIUS: f32 = 10.0;
const SHADOW_BLUR: f32 = 14.0;
const SHADOW_DROP: f32 = 8.0;
const SHADOW_ALPHA: f32 = 0.22;

fn display_image(img: &image::RgbaImage, logical: f32, radius: f32, scale: f32) -> Image {
    let px = (logical * scale).round().max(1.0) as u32;
    let sized = if img.dimensions() == (px, px) {
        img.clone()
    } else {
        image::imageops::resize(img, px, px, image::imageops::FilterType::CatmullRom)
    };
    Image::from_rgba8(rounded(sized.as_raw(), px, px, radius * scale))
}

fn load_image(path: &std::path::Path, logical: f32, scale: f32) -> Image {
    match image::open(path) {
        Ok(img) => display_image(&img.into_rgba8(), logical, TILE_RADIUS, scale),
        Err(_) => Image::default(),
    }
}

fn soft_shadow(scale: f32) -> Image {
    let margin = (2.0 * SHADOW_BLUR * scale).round() as u32;
    let size = (PREVIEW_SIZE * scale).round() as u32;
    let drop = (SHADOW_DROP * scale).round() as u32;
    let full = size + 2 * margin;
    let radius = PREVIEW_RADIUS * scale;
    let mut shape = image::RgbaImage::new(full, full);
    for y in 0..size.min(full - margin - drop) {
        for x in 0..size {
            let a = 255.0 * SHADOW_ALPHA * corner_coverage(x, y, size, size, radius);
            shape.put_pixel(x + margin, y + margin + drop, image::Rgba([0, 0, 0, a as u8]));
        }
    }
    let blurred = image::imageops::blur(&shape, SHADOW_BLUR * scale / 2.0);
    Image::from_rgba8(SharedPixelBuffer::clone_from_slice(blurred.as_raw(), full, full))
}

fn corner_coverage(x: u32, y: u32, width: u32, height: u32, radius: f32) -> f32 {
    let (w, h) = (width as f32, height as f32);
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let dx = (radius - px).max(px - (w - radius)).max(0.0);
    let dy = (radius - py).max(py - (h - radius)).max(0.0);
    if dx == 0.0 || dy == 0.0 {
        return 1.0;
    }
    (radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0)
}

fn rounded(rgba: &[u8], width: u32, height: u32, radius: f32) -> SharedPixelBuffer<Rgba8Pixel> {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba, width, height);
    let pixels = buffer.make_mut_slice();
    for y in 0..height {
        for x in 0..width {
            let coverage = corner_coverage(x, y, width, height, radius);
            if coverage < 1.0 {
                let p = &mut pixels[(y * width + x) as usize];
                p.a = (p.a as f32 * coverage) as u8;
            }
        }
    }
    buffer
}

const SHOW_EVENT: &str = "Local\\AtmosLcdShow";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn center(window: &slint::Window) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW};
    let mut area = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut area as *mut _ as *mut _, 0) } == 0 {
        return;
    }
    let size = window.size();
    let x = area.left + (area.right - area.left - size.width as i32) / 2;
    let y = area.top + (area.bottom - area.top - size.height as i32) / 2;
    window.set_position(slint::PhysicalPosition::new(x.max(area.left), y.max(area.top)));
}

pub fn show_running_instance() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    let name = wide(SHOW_EVENT);
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if !h.is_null() {
            SetEvent(h);
            CloseHandle(h);
        }
    }
}

fn listen_for_show() {
    use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    let name = wide(SHOW_EVENT);
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) } as usize;
    if event == 0 {
        return;
    }
    std::thread::spawn(move || {
        while unsafe { WaitForSingleObject(event as _, INFINITE) } == 0 {
            with_app(|app| app.show());
        }
    });
}

fn pick_files() -> Vec<PathBuf> {
    rfd::FileDialog::new()
        .set_title("选择要添加到图库的图片 / GIF / 视频")
        .add_filter("图片 / 视频", &[&["png", "jpg", "jpeg", "gif", "webp", "bmp"][..], &video::EXTENSIONS].concat())
        .pick_files()
        .unwrap_or_default()
}

fn tray_icon_image() -> tray_icon::Icon {
    let img = image::load_from_memory(include_bytes!("../ui/icon.png")).expect("embedded icon").into_rgba8();
    let (w, h) = img.dimensions();
    tray_icon::Icon::from_rgba(img.into_raw(), w, h).expect("valid icon")
}

fn relaunch_as_admin() -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let Ok(exe) = std::env::current_exe() else { return false };
    let verb = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let params = wide("--show");
    let rc = unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), params.as_ptr(), std::ptr::null(), SW_SHOWNORMAL)
    };
    (rc as isize) > 32
}

pub fn run(show_on_start: bool) -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load();
    let window = AppWindow::new()?;
    load_into_window(&window, &config);

    let preview_live = Arc::new(AtomicBool::new(false));
    let hooks = {
        let status_window = window.as_weak();
        Hooks {
            preview: preview_live.clone(),
            frame: Box::new(move |pixmap| {
                let rgba = pixmap.data().to_vec();
                with_app(move |app| app.set_preview_frame(rgba));
            }),
            status: Box::new(move |status| {
                let (kind, text, detail) = match status {
                    Status::Connected => (0, "已连接", String::new()),
                    Status::Loading => (2, "加载中", String::new()),
                    Status::NotFound => (1, "寻找冷头中", String::new()),
                    Status::Error(e) => (3, "连接异常", e),
                };
                let _ = status_window.upgrade_in_event_loop(move |w| {
                    w.set_status_kind(kind);
                    w.set_status(text.into());
                    w.set_notice(detail.into());
                });
            }),
            storage: Box::new(|event| with_app(move |app| app.storage_event(event))),
        }
    };
    let worker = Worker::spawn(config.clone(), hooks);

    let (menu, tray) = TrayMenu::build();
    tray.sync(&config);
    let _tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("龙影二代 LCD 控制台")
        .with_icon(tray_icon_image())
        .build()?;

    let app = Rc::new(RefCell::new(App {
        draft: config.clone(),
        config,
        pixel_ed: PixelEditor::new(),
        crop_session: None,
        widget_drag: None,
        worker,
        window: window.clone_strong(),
        tray,
        importer: Importer::spawn(),
        device_slots: vec![false; slots::COUNT],
        storing: (0..slots::COUNT).map(|_| None).collect(),
        notice_timer: slint::Timer::default(),
        scale: 0.0,
        last_frame: None,
        preview_live: preview_live.clone(),
        restore_timer: slint::Timer::default(),
        placed: false,
    }));
    app.borrow_mut().rescale();
    app.borrow().refresh_slots();
    app.borrow_mut().refresh_gallery();
    app.borrow().refresh_pixel_summary();
    // Refresh PawnIO admin-elevation button shortly after worker initializes Stats.
    let admin_win = window.as_weak();
    let admin_check_timer = slint::Timer::default();
    admin_check_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(600), move || {
        if let Some(w) = admin_win.upgrade() {
            w.set_cpu_temp_needs_admin(stats::pawnio_needs_admin());
        }
    });

    MenuEvent::set_event_handler(Some(|event: MenuEvent| {
        let _ = slint::invoke_from_event_loop(move || {
            APP.with(|a| {
                if let Some(app) = a.borrow().as_ref() {
                    app.borrow_mut().handle_menu(&event.id);
                }
            })
        });
    }));
    TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
        if let TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } = event {
            with_app(|app| app.show());
        }
    }));
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    listen_for_show();

    {
        let app = app.clone();
        window.on_settings_changed(move || {
            let c = app.borrow().from_window();
            app.borrow_mut().stage(c);
        });
    }
    {
        let app = app.clone();
        window.on_apply_changes(move || app.borrow_mut().apply_draft());
    }
    {
        let app = app.clone();
        window.on_select_preset(move |style| app.borrow_mut().select_preset(style));
    }
    {
        let app = app.clone();
        window.on_select_play_mode(move |mode| app.borrow_mut().select_play_mode(mode));
    }
    {
        let app = app.clone();
        window.on_add_items(move || {
            for path in pick_files() {
                app.borrow().importer.add(path, None);
            }
        });
    }
    {
        let app = app.clone();
        window.on_import_official(move || app.borrow_mut().import_official_presets());
    }
    {
        let app = app.clone();
        window.on_select_item(move |id| app.borrow_mut().select_item(&id));
    }
    {
        let app = app.clone();
        window.on_delete_item(move |id| {
            let name = gallery::list().into_iter().find(|i| i.id == id.as_str()).map(|i| i.name).unwrap_or_default();
            let confirmed = rfd::MessageDialog::new()
                .set_title("从图库移除")
                .set_description(format!("确定要从图库中移除「{name}」吗？（不会删除硬盘上的原文件）"))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if confirmed == rfd::MessageDialogResult::Yes {
                app.borrow_mut().delete_item(&id);
            }
        });
    }
    {
        let app = app.clone();
        window.on_drop_item(move |id, i| {
            let slot = i as usize;
            let filled = app.borrow().device_slots.get(slot) == Some(&true);
            if filled
                && rfd::MessageDialog::new()
                    .set_title("冷头内置存储")
                    .set_description(format!("确定要覆盖槽位 {} 中已有的素材吗？", slot + 1))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show()
                    != rfd::MessageDialogResult::Yes
            {
                return;
            }
            app.borrow_mut().store_slot(slot, id.to_string());
        });
    }
    {
        let app = app.clone();
        window.on_clear_slot(move |i| app.borrow_mut().clear_slot(i as usize));
    }
    {
        let app = app.clone();
        window.on_toggle_offline(move || app.borrow_mut().toggle_offline());
    }
    {
        let app = app.clone();
        window.on_toggle_display_in_sleep(move || app.borrow_mut().toggle_display_in_sleep());
    }
    {
        let app = app.clone();
        window.on_toggle_autostart(move || {
            let next = !autostart::is_enabled();
            app.borrow().set_autostart(next);
        });
    }
    {
        let app = app.clone();
        window.on_reconnect(move || {
            app.borrow().worker.reconnect();
            app.borrow().notify("正在重新连接冷头...");
        });
    }
    {
        let app = app.clone();
        window.on_elevate_for_cpu_temp(move || {
            if relaunch_as_admin() {
                let _ = slint::quit_event_loop();
            } else {
                app.borrow().notify("已取消管理员提权");
            }
        });
    }
    // Custom Pixel Import & Export / Bg / Draggable Widgets callbacks
    {
        let app = app.clone();
        window.on_pixel_set_grid(move |i| app.borrow_mut().pixel_set_grid(i));
    }
    {
        let app = app.clone();
        window.on_pixel_import_gif(move || app.borrow_mut().pixel_import_gif());
    }
    {
        let app = app.clone();
        window.on_pixel_export_gallery(move || app.borrow_mut().pixel_export_to_gallery());
    }
    {
        let app = app.clone();
        window.on_pixel_set_bg(move |r, g, b| app.borrow_mut().pixel_set_bg(r, g, b));
    }
    {
        let app = app.clone();
        window.on_pixel_reset_widgets(move || app.borrow_mut().pixel_reset_widgets());
    }
    {
        let app = app.clone();
        window.on_preview_pointer_down(move |x, y| app.borrow_mut().preview_pointer_down(x, y));
    }
    {
        let app = app.clone();
        window.on_preview_pointer_move(move |x, y| app.borrow_mut().preview_pointer_move(x, y));
    }
    {
        let app = app.clone();
        window.on_preview_pointer_up(move || app.borrow_mut().preview_pointer_up());
    }
    // Interactive Crop Modal callbacks
    {
        let app = app.clone();
        window.on_crop_pointer_down(move |x, y| app.borrow_mut().crop_pointer_down(x, y));
    }
    {
        let app = app.clone();
        window.on_crop_pointer_move(move |x, y| app.borrow_mut().crop_pointer_move(x, y));
    }
    {
        let app = app.clone();
        window.on_crop_pointer_up(move || app.borrow_mut().crop_pointer_up());
    }
    {
        let app = app.clone();
        window.on_crop_wheel(move |x, y, dir| app.borrow_mut().crop_wheel(x, y, dir));
    }
    {
        let app = app.clone();
        window.on_crop_scale_changed(move || app.borrow_mut().crop_scale_changed());
    }
    {
        let app = app.clone();
        window.on_crop_option_changed(move || app.borrow().refresh_crop_ui());
    }
    {
        let app = app.clone();
        window.on_crop_reset(move || app.borrow_mut().crop_reset());
    }
    {
        let app = app.clone();
        window.on_crop_cancel(move || app.borrow_mut().crop_cancel());
    }
    {
        let app = app.clone();
        window.on_crop_confirm(move || app.borrow_mut().crop_confirm());
    }

    if !Config::exists() {
        app.borrow().config.save()?;
        app.borrow_mut().show();
    } else if show_on_start {
        app.borrow_mut().show();
    }
    window.window().on_close_requested(move || {
        preview_live.store(false, Ordering::Relaxed);
        slint::CloseRequestResponse::HideWindow
    });
    slint::run_event_loop_until_quit()?;
    APP.with(|a| *a.borrow_mut() = None);
    Ok(())
}

thread_local! {
    static APP: RefCell<Option<Rc<RefCell<App>>>> = const { RefCell::new(None) };
}
