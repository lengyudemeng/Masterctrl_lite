//! Persistent settings in `%APPDATA%\atmos-lcd\config.txt` as `key=value` lines.

use std::path::PathBuf;

pub const LAYOUT_COUNT: u8 = 6;
pub const THEME_COUNT: u8 = 6;
pub const METRIC_COUNT: u8 = 5;
pub const PIXEL_STYLE_COUNT: u8 = 5;
pub const PIXEL_SHAPE_COUNT: u8 = 3;
pub const PIXEL_COLOR_COUNT: u8 = 6;
pub const PIXEL_ICON_COUNT: u8 = 5;
pub const PIXEL_ART_COLOR_MODE_COUNT: u8 = 3;
pub const PIXEL_ART_SPEED_COUNT: u8 = 4;
pub const PIXEL_ART_HUD_COUNT: u8 = 3;
pub const PIXEL_WIDGET_SCALE_COUNT: u8 = 3;
pub const OVERLAY_MODE_COUNT: u8 = 4;
pub const OVERLAY_POS_COUNT: u8 = 3;
pub const OVERLAY_COLOR_COUNT: u8 = 5;

/// Independently selectable hardware telemetry metric for dashboard slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Metric {
    CpuTemp = 0,
    CpuLoad = 1,
    GpuTemp = 2,
    GpuLoad = 3,
    MemLoad = 4,
}

impl Metric {
    pub fn from_u8(v: u8) -> Metric {
        match v {
            0 => Metric::CpuTemp,
            1 => Metric::CpuLoad,
            2 => Metric::GpuTemp,
            3 => Metric::GpuLoad,
            _ => Metric::MemLoad,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Clockwise screen rotation in degrees: 0..360 in 30-degree steps (default 180°).
    pub rotation: u16,
    pub brightness: u8,
    /// `system`, `pixel`, `clock` or `gallery`.
    pub screen: String,
    /// Gallery item id shown by the `gallery` screen.
    pub item: Option<String>,
    /// Don't stream; let the cooler play its stored media.
    pub offline: bool,
    /// Keep the LCD showing stored media while the PC sleeps.
    pub display_in_sleep: bool,

    // --- 官方表盘预设与数据槽绑定 ---
    /// 0: 科技光谱, 1: 幻紫水晶, 2: 六边形光谱, 3: 点阵霓虹, 4: 酷冷双环, 5: 液态填充
    pub layout_style: u8,
    /// 0..=5 主题配色编号
    pub theme_index: u8,
    /// 主数据槽指标 (0: CPU温度, 1: CPU负载, 2: GPU温度, 3: GPU占用, 4: 内存)
    pub slot1_metric: u8,
    /// 副数据槽指标 (用于双指标预设; 同上)
    pub slot2_metric: u8,

    // --- 独立指标显示开关 ---
    pub show_cpu_temp: bool,
    pub show_cpu: bool,
    pub show_gpu_temp: bool,
    pub show_gpu_load: bool,
    pub show_mem: bool,
    pub show_clock: bool,

    /// 高温告警阈值 (°C), 60..=95
    pub warn_temp: u8,
    /// 自定义冷头文字（支持中文）
    pub custom_text: String,

    // --- 像素点阵表盘（Nothing OS / 龙影二代像素冷头风格）---
    /// 0: Nothing时钟, 1: 双数点阵, 2: 龙影像素, 3: 极客矩阵, 4: 自定义像素
    pub pixel_style: u8,
    /// 0: 圆形LED, 1: 方形像素, 2: 六边形点阵
    pub pixel_dot_shape: u8,
    /// 0: Nothing红白, 1: 酷冷幻紫, 2: 矩阵绿, 3: 复古琥珀, 4: 冰川青蓝, 5: 极简纯白
    pub pixel_color_index: u8,
    /// 0: 酷冷六边, 1: 酷冷熊, 2: Nothing徽章, 3: 芯片, 4: 无
    pub pixel_icon: u8,
    /// 是否显示未点亮的暗色 LED 孔阵底纹
    pub pixel_show_grid: bool,
    /// 自定义像素色彩模式: 0: 原彩RGB, 1: ROG单色抖动, 2: Nothing双色
    pub pixel_art_color_mode: u8,
    /// 自定义像素动画倍速: 0: 0.5x, 1: 1.0x, 2: 1.5x, 3: 2.0x
    pub pixel_art_speed: u8,
    /// 自定义像素底部精简叠加: 0: 无, 1: 时间, 2: 主槽位指标
    pub pixel_art_hud: u8,
    /// 自定义像素画布自定义背景 RGB
    pub pixel_art_bg_r: u8,
    pub pixel_art_bg_g: u8,
    pub pixel_art_bg_b: u8,
    /// 自定义像素可拖动 CPU 悬浮模块
    pub pixel_art_show_cpu: bool,
    /// 0: CPU温度, 1: CPU负载
    pub pixel_art_cpu_mode: u8,
    pub pixel_art_cpu_x: i16,
    pub pixel_art_cpu_y: i16,
    /// 自定义像素可拖动 GPU 悬浮模块
    pub pixel_art_show_gpu: bool,
    /// 0: GPU温度, 1: GPU占用
    pub pixel_art_gpu_mode: u8,
    pub pixel_art_gpu_x: i16,
    pub pixel_art_gpu_y: i16,
    /// 自定义像素 CPU/GPU 模块缩放档位: 0: 小, 1: 中, 2: 大（严格按当前像素网格比例缩放）
    pub pixel_art_widget_scale: u8,

    // --- 背景媒体数据叠加层 ---
    pub overlay_enabled: bool,
    pub overlay_mode: u8,
    pub overlay_position: u8,
    pub overlay_dim: u8,
    pub overlay_scale: u8,
    pub overlay_color_index: u8,

    // --- 多画面定时轮播 ---
    pub carousel_enabled: bool,
    pub carousel_interval_secs: u16,
    pub carousel_include_system: bool,
    pub carousel_include_pixel: bool,
    pub carousel_include_clock: bool,
    pub carousel_include_gallery: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            rotation: 180,
            brightness: 80,
            screen: "system".into(),
            item: None,
            offline: false,
            display_in_sleep: false,
            layout_style: 0,
            theme_index: 0,
            slot1_metric: Metric::CpuLoad as u8,
            slot2_metric: Metric::GpuTemp as u8,
            show_cpu_temp: false,
            show_cpu: true,
            show_gpu_temp: true,
            show_gpu_load: false,
            show_mem: true,
            show_clock: true,
            warn_temp: 80,
            custom_text: String::new(),
            pixel_style: 0,
            pixel_dot_shape: 0,
            pixel_color_index: 0,
            pixel_icon: 0,
            pixel_show_grid: true,
            pixel_art_color_mode: 0,
            pixel_art_speed: 1,
            pixel_art_hud: 0,
            pixel_art_bg_r: 0,
            pixel_art_bg_g: 0,
            pixel_art_bg_b: 0,
            pixel_art_show_cpu: false,
            pixel_art_cpu_mode: 0,
            pixel_art_cpu_x: 240,
            pixel_art_cpu_y: 112,
            pixel_art_show_gpu: false,
            pixel_art_gpu_mode: 0,
            pixel_art_gpu_x: 240,
            pixel_art_gpu_y: 368,
            pixel_art_widget_scale: 1,
            overlay_enabled: false,
            overlay_mode: 0,
            overlay_position: 0,
            overlay_dim: 35,
            overlay_scale: 100,
            overlay_color_index: 0,
            carousel_enabled: false,
            carousel_interval_secs: 15,
            carousel_include_system: true,
            carousel_include_pixel: false,
            carousel_include_clock: true,
            carousel_include_gallery: true,
        }
    }
}

impl Config {
    fn path() -> PathBuf {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| ".".into());
        base.join("atmos-lcd").join("config.txt")
    }

    pub fn exists() -> bool {
        Self::path().exists()
    }

    pub fn load() -> Config {
        let Ok(text) = std::fs::read_to_string(Self::path()) else { return Config::default() };
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Config {
        let mut c = Config::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            match key.trim() {
                "rotation" => c.rotation = value.parse().map_or(c.rotation, snap_rotation),
                "brightness" => c.brightness = value.parse().map_or(c.brightness, |b: u8| b.min(100)),
                "screen" => c.screen = value.to_string(),
                "item" if !value.is_empty() => c.item = Some(value.into()),
                "offline" => c.offline = value == "1",
                "display_in_sleep" => c.display_in_sleep = value == "1",
                "layout_style" => c.layout_style = value.parse().map_or(c.layout_style, |v: u8| v.min(LAYOUT_COUNT - 1)),
                "theme_index" => c.theme_index = value.parse().map_or(c.theme_index, |v: u8| v.min(THEME_COUNT - 1)),
                "slot1_metric" => c.slot1_metric = value.parse().map_or(c.slot1_metric, |v: u8| v.min(METRIC_COUNT - 1)),
                "slot2_metric" => c.slot2_metric = value.parse().map_or(c.slot2_metric, |v: u8| v.min(METRIC_COUNT - 1)),
                "show_cpu_temp" => c.show_cpu_temp = value == "1",
                "show_cpu" => c.show_cpu = value == "1",
                "show_gpu_temp" => c.show_gpu_temp = value == "1",
                "show_gpu_load" => c.show_gpu_load = value == "1",
                "show_mem" => c.show_mem = value == "1",
                "show_clock" => c.show_clock = value == "1",
                "warn_temp" => c.warn_temp = value.parse().map_or(c.warn_temp, |v: u8| v.clamp(60, 95)),
                "custom_text" => c.custom_text = sanitize_text(value),
                "pixel_style" => c.pixel_style = value.parse().map_or(c.pixel_style, |v: u8| v.min(PIXEL_STYLE_COUNT - 1)),
                "pixel_dot_shape" => {
                    c.pixel_dot_shape = value.parse().map_or(c.pixel_dot_shape, |v: u8| v.min(PIXEL_SHAPE_COUNT - 1))
                }
                "pixel_color_index" => {
                    c.pixel_color_index = value.parse().map_or(c.pixel_color_index, |v: u8| v.min(PIXEL_COLOR_COUNT - 1))
                }
                "pixel_icon" => c.pixel_icon = value.parse().map_or(c.pixel_icon, |v: u8| v.min(PIXEL_ICON_COUNT - 1)),
                "pixel_show_grid" => c.pixel_show_grid = value == "1",
                "pixel_art_color_mode" => {
                    c.pixel_art_color_mode = value.parse().map_or(c.pixel_art_color_mode, |v: u8| v.min(PIXEL_ART_COLOR_MODE_COUNT - 1))
                }
                "pixel_art_speed" => {
                    c.pixel_art_speed = value.parse().map_or(c.pixel_art_speed, |v: u8| v.min(PIXEL_ART_SPEED_COUNT - 1))
                }
                "pixel_art_hud" => {
                    c.pixel_art_hud = value.parse().map_or(c.pixel_art_hud, |v: u8| v.min(PIXEL_ART_HUD_COUNT - 1))
                }
                "pixel_art_bg_r" => c.pixel_art_bg_r = value.parse().unwrap_or(c.pixel_art_bg_r),
                "pixel_art_bg_g" => c.pixel_art_bg_g = value.parse().unwrap_or(c.pixel_art_bg_g),
                "pixel_art_bg_b" => c.pixel_art_bg_b = value.parse().unwrap_or(c.pixel_art_bg_b),
                "pixel_art_show_cpu" => c.pixel_art_show_cpu = value == "1",
                "pixel_art_cpu_mode" => c.pixel_art_cpu_mode = value.parse().map_or(c.pixel_art_cpu_mode, |v: u8| v.min(1)),
                "pixel_art_cpu_x" => c.pixel_art_cpu_x = value.parse().map_or(c.pixel_art_cpu_x, |v: i16| v.clamp(64, 416)),
                "pixel_art_cpu_y" => c.pixel_art_cpu_y = value.parse().map_or(c.pixel_art_cpu_y, |v: i16| v.clamp(56, 424)),
                "pixel_art_show_gpu" => c.pixel_art_show_gpu = value == "1",
                "pixel_art_gpu_mode" => c.pixel_art_gpu_mode = value.parse().map_or(c.pixel_art_gpu_mode, |v: u8| v.min(1)),
                "pixel_art_gpu_x" => c.pixel_art_gpu_x = value.parse().map_or(c.pixel_art_gpu_x, |v: i16| v.clamp(64, 416)),
                "pixel_art_gpu_y" => c.pixel_art_gpu_y = value.parse().map_or(c.pixel_art_gpu_y, |v: i16| v.clamp(56, 424)),
                "pixel_art_widget_scale" => {
                    c.pixel_art_widget_scale =
                        value.parse().map_or(c.pixel_art_widget_scale, |v: u8| v.min(PIXEL_WIDGET_SCALE_COUNT - 1))
                }
                "overlay_enabled" => c.overlay_enabled = value == "1",
                "overlay_mode" => c.overlay_mode = value.parse().map_or(c.overlay_mode, |v: u8| v.min(OVERLAY_MODE_COUNT - 1)),
                "overlay_position" => c.overlay_position = value.parse().map_or(c.overlay_position, |v: u8| v.min(OVERLAY_POS_COUNT - 1)),
                "overlay_dim" => c.overlay_dim = value.parse().map_or(c.overlay_dim, |v: u8| v.min(80)),
                "overlay_scale" => c.overlay_scale = value.parse().map_or(c.overlay_scale, |v: u8| v.clamp(70, 140)),
                "overlay_color_index" => {
                    c.overlay_color_index = value.parse().map_or(c.overlay_color_index, |v: u8| v.min(OVERLAY_COLOR_COUNT - 1))
                }
                "carousel_enabled" => c.carousel_enabled = value == "1",
                "carousel_interval_secs" => {
                    c.carousel_interval_secs = value.parse().map_or(c.carousel_interval_secs, |v: u16| v.clamp(5, 300))
                }
                "carousel_include_system" => c.carousel_include_system = value == "1",
                "carousel_include_pixel" => c.carousel_include_pixel = value == "1",
                "carousel_include_clock" => c.carousel_include_clock = value == "1",
                "carousel_include_gallery" => c.carousel_include_gallery = value == "1",
                _ => {}
            }
        }
        c
    }

    pub fn serialize(&self) -> String {
        format!(
            concat!(
                "rotation={}\n",
                "brightness={}\n",
                "screen={}\n",
                "item={}\n",
                "offline={}\n",
                "display_in_sleep={}\n",
                "layout_style={}\n",
                "theme_index={}\n",
                "slot1_metric={}\n",
                "slot2_metric={}\n",
                "show_cpu_temp={}\n",
                "show_cpu={}\n",
                "show_gpu_temp={}\n",
                "show_gpu_load={}\n",
                "show_mem={}\n",
                "show_clock={}\n",
                "warn_temp={}\n",
                "custom_text={}\n",
                "pixel_style={}\n",
                "pixel_dot_shape={}\n",
                "pixel_color_index={}\n",
                "pixel_icon={}\n",
                "pixel_show_grid={}\n",
                "pixel_art_color_mode={}\n",
                "pixel_art_speed={}\n",
                "pixel_art_hud={}\n",
                "pixel_art_bg_r={}\n",
                "pixel_art_bg_g={}\n",
                "pixel_art_bg_b={}\n",
                "pixel_art_show_cpu={}\n",
                "pixel_art_cpu_mode={}\n",
                "pixel_art_cpu_x={}\n",
                "pixel_art_cpu_y={}\n",
                "pixel_art_show_gpu={}\n",
                "pixel_art_gpu_mode={}\n",
                "pixel_art_gpu_x={}\n",
                "pixel_art_gpu_y={}\n",
                "pixel_art_widget_scale={}\n",
                "overlay_enabled={}\n",
                "overlay_mode={}\n",
                "overlay_position={}\n",
                "overlay_dim={}\n",
                "overlay_scale={}\n",
                "overlay_color_index={}\n",
                "carousel_enabled={}\n",
                "carousel_interval_secs={}\n",
                "carousel_include_system={}\n",
                "carousel_include_pixel={}\n",
                "carousel_include_clock={}\n",
                "carousel_include_gallery={}\n",
            ),
            self.rotation,
            self.brightness,
            self.screen,
            self.item.as_deref().unwrap_or(""),
            self.offline as u8,
            self.display_in_sleep as u8,
            self.layout_style.min(LAYOUT_COUNT - 1),
            self.theme_index.min(THEME_COUNT - 1),
            self.slot1_metric.min(METRIC_COUNT - 1),
            self.slot2_metric.min(METRIC_COUNT - 1),
            self.show_cpu_temp as u8,
            self.show_cpu as u8,
            self.show_gpu_temp as u8,
            self.show_gpu_load as u8,
            self.show_mem as u8,
            self.show_clock as u8,
            self.warn_temp.clamp(60, 95),
            sanitize_text(&self.custom_text),
            self.pixel_style.min(PIXEL_STYLE_COUNT - 1),
            self.pixel_dot_shape.min(PIXEL_SHAPE_COUNT - 1),
            self.pixel_color_index.min(PIXEL_COLOR_COUNT - 1),
            self.pixel_icon.min(PIXEL_ICON_COUNT - 1),
            self.pixel_show_grid as u8,
            self.pixel_art_color_mode.min(PIXEL_ART_COLOR_MODE_COUNT - 1),
            self.pixel_art_speed.min(PIXEL_ART_SPEED_COUNT - 1),
            self.pixel_art_hud.min(PIXEL_ART_HUD_COUNT - 1),
            self.pixel_art_bg_r,
            self.pixel_art_bg_g,
            self.pixel_art_bg_b,
            self.pixel_art_show_cpu as u8,
            self.pixel_art_cpu_mode.min(1),
            self.pixel_art_cpu_x.clamp(64, 416),
            self.pixel_art_cpu_y.clamp(56, 424),
            self.pixel_art_show_gpu as u8,
            self.pixel_art_gpu_mode.min(1),
            self.pixel_art_gpu_x.clamp(64, 416),
            self.pixel_art_gpu_y.clamp(56, 424),
            self.pixel_art_widget_scale.min(PIXEL_WIDGET_SCALE_COUNT - 1),
            self.overlay_enabled as u8,
            self.overlay_mode.min(OVERLAY_MODE_COUNT - 1),
            self.overlay_position.min(OVERLAY_POS_COUNT - 1),
            self.overlay_dim.min(80),
            self.overlay_scale.clamp(70, 140),
            self.overlay_color_index.min(OVERLAY_COLOR_COUNT - 1),
            self.carousel_enabled as u8,
            self.carousel_interval_secs.clamp(5, 300),
            self.carousel_include_system as u8,
            self.carousel_include_pixel as u8,
            self.carousel_include_clock as u8,
            self.carousel_include_gallery as u8,
        )
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.serialize())
    }

    /// Official MasterCTRL always keeps firmware `degree = 0` and rotates frames in software.
    /// Doing the same guarantees both MasterCTRL and MasterCTRL Light stay 100% upright and aligned.
    pub fn split_rotation(&self) -> (u16, f32) {
        (0, (self.rotation % 360) as f32)
    }
}

fn sanitize_text(s: &str) -> String {
    s.chars().filter(|&c| c != '\r' && c != '\n').take(32).collect()
}

fn snap_rotation(degrees: u16) -> u16 {
    (degrees.saturating_add(15) / 30 * 30) % 360
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_split() {
        let at = |rotation| Config { rotation, ..Config::default() }.split_rotation();
        assert_eq!(at(0), (0, 0.0));
        assert_eq!(at(60), (0, 60.0));
        assert_eq!(at(180), (0, 180.0));
        assert_eq!(at(300), (0, 300.0));
        assert_eq!(at(330), (0, 330.0));
    }

    #[test]
    fn rotation_snaps_to_30_degrees() {
        assert_eq!(snap_rotation(0), 0);
        assert_eq!(snap_rotation(44), 30);
        assert_eq!(snap_rotation(46), 60);
        assert_eq!(snap_rotation(350), 0);
    }

    #[test]
    fn config_round_trip_custom_fields() {
        let orig = Config {
            rotation: 180,
            brightness: 65,
            screen: "gallery".into(),
            item: Some("abc123".into()),
            offline: false,
            display_in_sleep: true,
            layout_style: 4,
            theme_index: 2,
            slot1_metric: Metric::CpuTemp as u8,
            slot2_metric: Metric::GpuTemp as u8,
            show_cpu_temp: true,
            show_cpu: true,
            show_gpu_temp: true,
            show_gpu_load: false,
            show_mem: true,
            show_clock: false,
            warn_temp: 75,
            custom_text: "龙影二代 LCD".into(),
            pixel_style: 4,
            pixel_dot_shape: 1,
            pixel_color_index: 3,
            pixel_icon: 1,
            pixel_show_grid: false,
            pixel_art_color_mode: 2,
            pixel_art_speed: 3,
            pixel_art_hud: 1,
            pixel_art_bg_r: 22,
            pixel_art_bg_g: 11,
            pixel_art_bg_b: 38,
            pixel_art_show_cpu: true,
            pixel_art_cpu_mode: 1,
            pixel_art_cpu_x: 180,
            pixel_art_cpu_y: 120,
            pixel_art_show_gpu: true,
            pixel_art_gpu_mode: 0,
            pixel_art_gpu_x: 300,
            pixel_art_gpu_y: 350,
            pixel_art_widget_scale: 2,
            overlay_enabled: true,
            overlay_mode: 1,
            overlay_position: 2,
            overlay_dim: 45,
            overlay_scale: 115,
            overlay_color_index: 3,
            carousel_enabled: true,
            carousel_interval_secs: 20,
            carousel_include_system: true,
            carousel_include_pixel: true,
            carousel_include_clock: false,
            carousel_include_gallery: true,
        };
        let parsed = Config::parse(&orig.serialize());
        assert_eq!(parsed, orig);
    }
}
