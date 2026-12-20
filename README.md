# MasterCTRL Light · 龙影二代 LCD 轻量控制台

基于开源项目 [KastanEr/atmos-lcd](https://github.com/KastanEr/atmos-lcd)（MIT License）二次开发的 **酷冷至尊 龙影二代 LCD（MasterLiquid Atmos II LCD，USB `2516:0222`）** 轻量级替代软件。

单可执行文件、系统托盘静默常驻、无需后台服务与数据库，**已完全实现脱离官方 MasterCTRL 独立冷启控制**。

> **说明**：本公开版本已移除所有酷冷至尊官方提取的图片/字体素材。监控表盘采用纯矢量程序化绘制（`tiny-skia`），数字与拉丁字体使用原项目内置的开源 **Pretendard**（SIL OFL），中文字体按需加载 Windows 系统字体。

![表盘与像素预览](docs/preview_showcase.png)

---

## 核心功能

- **完全脱离官方 MasterCTRL 独立控制**：
  - 复刻官方 `CMAgent.exe`（`LCDATMOSV2SubDevice::Introspect`）冷启握手序列，冷重启电脑后无需启动官方控制中心即可直接唤醒并控制冷头。
- **全面简体中文界面**：
  - 简洁的左右分栏控制台、中文系统托盘菜单与冷头屏幕中文渲染。
  - 所有修改需点击左下角 **「应用」** 才会推送到冷头，状态与重连按钮集中布局。
- **监控表盘（纯矢量预设）**：
  - 6 套纯矢量风格：`科技光谱` / `幻紫水晶` / `六边形光谱` / `点阵霓虹` / `酷冷双环` / `液态填充`。
  - 6 套主题配色，主/副槽位完全解耦（独立选择 CPU 温度、CPU 负载、GPU 温度、GPU 负载、内存占用），支持高温告警变色、时钟与自定义签名文字。
- **像素 / 点阵表盘（含自定义 GIF / 图片转像素）**：
  - 4 套内置点阵预设：`Nothing时钟` / `双数点阵` / `龙影像素` / `极客矩阵`。
  - 第 5 种模式 **「自定义像素」**：
    - 支持 `16×16` / `32×32` / `64×64` 三种点阵分辨率。
    - 导入 PNG / JPG / GIF / WebP 时支持**交互式框选裁剪**（拖拽平移、四角缩放、**滚轮缩放**、允许放大到超出原图 220% 透明留白）。
    - 紧凑单行调色盘自定义背景颜色；**CPU / GPU 模块**支持直接在左侧圆形预览上拖拽、**小 / 中 / 大** 缩放、透明背景与磁吸自动对齐参考线。
    - 支持 **导出为预设** 至图库（可直接写入冷头 5 个离线存储槽）。
- **内置 AMD CPU 温度读取（PawnIO）**：
  - 内置官方签名模块 `AMDFamily17.bin`（来自 [namazso/PawnIO.Modules](https://github.com/namazso/PawnIO.Modules)），在已安装 PawnIO 驱动的 AMD Ryzen 平台上（Zen 1–Zen 5）通过 `THM_TCON_CUR_TMP` 读取 `Tctl`，无权限时提供一键「提权读取 CPU 温度」。同时兼容 HWiNFO64 / MSI Afterburner 回退读取。
- **图库媒体、实时叠加与离线存储**：
  - 导入图片 / GIF / WebP / MP4 到图库，支持叠加监控/时钟/文字与背景压暗。
  - 图库与 5 个冷头内置离线存储槽整合在同一编辑页，支持拖拽上传与一键切换离线模式。
- **方向旋转与官方保持一致**：
  - 固件 `degree` 始终保持 `0`，`90° / 180° / 270°` 采用无损整数像素软件旋转，与官方 MasterCTRL 画面方向完全一致。

---

## 相比原版 `KastanEr/atmos-lcd` 的主要修改

| 模块 | 原版 `KastanEr/atmos-lcd` | 本项目修改 |
| --- | --- | --- |
| **冷启独立控制** (`src/hid.rs`, `src/device.rs`) | 共用异步写句柄调用 `HidD_SetOutputReport`，冷启动可能握手失败需先开官方软件 | 拆出独立同步 `control` 句柄，改用 `IOCTL_HID_SET_OUTPUT_REPORT (0x000B0195)`，补齐 `GetFeature(0x01/0x14)` → `[0x02, 0x04]` → `POST param` 重试握手及 `[0x02, 0x03]` 保活 |
| **旋转方向对齐** (`src/config.rs`, `src/render.rs`) | 90° 倍数写入固件 `POST rotate` | 固件 `degree` 固定为 `0`（与官方一致），增加无损 `90° / 180° / 270°` 软件旋转快路径 |
| **监控表盘** (`src/scenes.rs`) | 单一系统监控圆环 | 扩展为 6 套纯矢量风格 + 6 套配色 + 主/副槽位解耦 + 高温告警 + 自定义文字 + 实时叠加 |
| **像素表盘** (`src/pixel.rs`, `src/pixel_art.rs`) | 无 | 新增 4 套点阵预设 + `16/32/64` 自定义像素 GIF/图片导入、交互式裁剪框、可拖动磁吸 CPU/GPU 模块与图库导出 |
| **CPU 温度** (`src/stats.rs`, `assets/pawnio/`) | 仅 HWiNFO64 / Afterburner | 新增 PawnIO 内置 AMD Family 17h–1Ah `Tctl` 温度读取与一键 UAC 提权重启（修复单实例互斥锁句柄泄漏） |
| **界面与本地化** (`ui/app.slint`, `src/app.rs`) | 英文界面、多页面标签 | 全面简体中文重构，精简为左右分栏 + 统一左下角状态/重连/应用栏，图库与离线存储合并 |
| **构建配置** (`.cargo/config.toml`) | Linux MinGW 交叉编译 | 改为原生 Windows MSVC 构建 |
| **性能与资源** (`src/worker.rs`) | 单帧直推 | 自定义像素动画预编码为 `active_pixel.bin` 零重编码直推；多图叠加每秒缓存一次并限帧 20 fps |

---

## 编译与运行（Windows MSVC）

### 环境要求
- Windows 10/11 x64
- Rust 工具链（MSVC target）+ Visual Studio Build Tools（Desktop development with C++）
- （可选）AMD CPU 温度直读需安装 [PawnIO](https://pawnio.eu/) 驱动

### 构建命令

```powershell
cargo test
cargo build --release
# 生成单文件: target\release\atmos-lcd.exe
```

### 使用与脱离官方自启

1. 首次切换时停用官方 `MasterCTRLService` 并移除其开机自启（无需卸载）：
   ```powershell
   Stop-Service MasterCTRLService -Force -ErrorAction SilentlyContinue
   Set-Service MasterCTRLService -StartupType Manual
   Stop-Process -Name CMAgent,CMTrayApp,NowPlaying,NowPlayingLauncher -Force -ErrorAction SilentlyContinue
   Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "MasterCTRL" -ErrorAction SilentlyContinue
   Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "MasterCTRLNowPlaying" -ErrorAction SilentlyContinue
   ```
2. 双击运行 `target\release\atmos-lcd.exe`（关闭窗口最小化到托盘继续推送，托盘右键可开启「开机自动启动」）。
3. 命令行调试示例：
   - `atmos-lcd.exe param`：测试冷启握手并输出设备参数 JSON
   - `atmos-lcd.exe preview system out.jpg`：离线渲染监控表盘预览图
   - `atmos-lcd.exe preview pixel 0 out.jpg`：离线渲染像素表盘预览图

---

## 开源协议与致谢

- 本项目遵循 **MIT License**，完整保留原作者版权声明，详见 [LICENSE](LICENSE)。
- 上游项目：[KastanEr/atmos-lcd](https://github.com/KastanEr/atmos-lcd)（协议文档见 [PROTOCOL.md](PROTOCOL.md)）
- 开源字体：`ui/fonts/Pretendard-*.otf`（SIL Open Font License 1.1，见 `ui/fonts/LICENSE.txt`）
- AMD 温度模块：`assets/pawnio/AMDFamily17.bin` 来自 [namazso/PawnIO.Modules](https://github.com/namazso/PawnIO.Modules)
- 协作开发：Google Gemini
