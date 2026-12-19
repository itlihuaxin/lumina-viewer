# Lumina Image Viewer

[![CI](https://github.com/itlihuaxin/lumina-viewer/actions/workflows/ci.yml/badge.svg)](https://github.com/itlihuaxin/lumina-viewer/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/itlihuaxin/lumina-viewer?include_prereleases)](https://github.com/itlihuaxin/lumina-viewer/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11-0078D6.svg)](https://github.com/itlihuaxin/lumina-viewer)

使用 **Rust + egui 0.38（eframe / OpenGL glow）** 开发的轻量、现代、GPU 加速 Windows 图片查看器，旨在替代 Windows 自带照片应用。

## 核心特性

- **极速 GPU 渲染与预加载**：基于 `egui` + `eframe`（OpenGL `glow`）轻量 GPU 渲染管线，内置后台多线程解码、LRU 内存缓存与相邻图片预取，零 BGRA 通道拷贝，大目录翻页瞬时响应。
- **主流格式与动图/矢量支持**：
  - 静态图：`PNG`、`JPEG`、`WebP`、`BMP`、`ICO`、`TIFF`、`TGA`、`QOI`、`PNM`、`HDR`、`DDS`、`EXR`
  - 动图：`GIF`、`Animated WebP`（支持播放/暂停与帧计数显示）
  - 矢量图：`SVG`（基于 `resvg` 高分辨率光栅化）
  - 自动读取并校正手机照片的 **EXIF 方向信息**
- **现代沉浸式悬浮界面**：
  - 无边框自绘标题栏（支持原生窗口拖拽、双击最大化、最小化/最大化/关闭按钮）
  - 鼠标静止自动隐藏悬浮控制栏与左右切换箭头
  - 深色 / 浅色主题切换与透明棋盘格背景
  - 可折叠右侧 EXIF 与图片元数据信息面板
- **流畅画布交互**：
  - 鼠标滚轮以指针为中心无级缩放（5% – 3200%）
  - 鼠标左键拖拽平移、双击在“适应窗口”与“1:1 原始尺寸”之间切换
  - 顺/逆时针 90° 旋转、水平/垂直镜像翻转
- **Windows 系统深度集成**：
  - 命令行传参直接打开图片或文件夹、支持直接拖拽文件/文件夹进窗口
  - 单实例窗口与 **⚡ 秒开常驻** 模式（默认开启：关闭窗口时释放图片显存并缩入系统托盘，下次双击任意图片 ~30–80ms 瞬开；标题栏 `⚡` 按钮可随时开关，右键托盘或 `Ctrl+Q` / `--quit` 彻底退出；支持 `--new-window` / `-n` 强制新开窗口）
  - 一键复制到系统剪贴板、移至 Windows 回收站、在资源管理器中定位、设为桌面壁纸
  - 提供 HKCU 注册脚本，无需管理员权限即可加入右键“打开方式”与 Windows“默认应用”列表

## 安装与使用

### 方式一：下载预编译版本（推荐）

1. 前往 [Releases](https://github.com/itlihuaxin/lumina-viewer/releases) 下载最新的 `lumina-viewer-*-windows-x86_64.zip` 并解压到任意目录。
2. 直接双击 `lumina-viewer.exe` 使用，或运行脚本将其设为 Windows 默认图片查看器（无需管理员权限）：
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\scripts\install-default-viewer.ps1
   ```

### 方式二：从源码编译

**环境要求**：Windows 10 / 11、Rust 1.85+（Edition 2024）、Visual Studio C++ Build Tools。

```powershell
# 1. 克隆仓库
git clone https://github.com/itlihuaxin/lumina-viewer.git
cd lumina-viewer

# 2. 编译 Release 版本（纯 GUI 窗口，无命令行黑框）
cargo build --release

# 3. 注册到 Windows“打开方式”与“默认应用”（无需管理员权限）
powershell -ExecutionPolicy Bypass -File .\scripts\install-default-viewer.ps1

# 如需卸载文件关联：
powershell -ExecutionPolicy Bypass -File .\scripts\uninstall-default-viewer.ps1
```

## 常用快捷键

| 快捷键 | 功能 |
| :--- | :--- |
| `←` / `→` 或 `A` / `D` 或 `PageUp` / `PageDown` | 上一张 / 下一张图片 |
| `Home` / `End` | 第一张 / 最后一张图片 |
| `滚轮` / `+` / `-` | 以光标为中心缩放 / 放大 / 缩小 |
| `0` / `F` / `双击画布` | 适应窗口 / 切换 1:1 原始尺寸 |
| `1` | 1:1 原始尺寸 (100%) |
| `R` / `Shift+R` | 顺时针 / 逆时针旋转 90° |
| `H` / `V` | 水平翻转 / 垂直翻转 |
| `Space` | 动图播放/暂停（静态图则重置视图） |
| `F11` / `Enter` | 全屏切换 |
| `I` | 显示/隐藏右侧 EXIF 与图片信息面板 |
| `S` | 打开/关闭排序与日期分组菜单（支持名称/修改日期/创建日期/大小、递增/递减、按修改日期分组、同步 Windows 资源管理器顺序） |
| `T` | 切换透明棋盘格背景 |
| `L` | 切换深色 / 浅色主题 |
| `Ctrl+O` / `Ctrl+Shift+O` | 打开图片文件 / 打开图片文件夹 |
| `Ctrl+C` / `Ctrl+Shift+C` | 复制图片到剪贴板 / 复制文件路径 |
| `Ctrl+E` | 在 Windows 资源管理器中定位文件 |
| `Delete` | 安全移至 Windows 回收站并切换下一张 |
| `Esc` | 退出全屏或关闭信息面板 |
| `Ctrl+W` / `Ctrl+Q` | 关闭窗口（常驻开启时缩入托盘） / 彻底退出 Lumina |

## 参与贡献

欢迎提交 Issue 反馈问题、提出新功能建议，或直接发起 Pull Request 优化代码与性能！详情请参阅 [CONTRIBUTING.md](CONTRIBUTING.md)。

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
